// 本地反代视图：运行状态、参数配置、12 客户端一键接入、请求日志与按账号用量（1:1 Ant Design Vue 视觉还原）
use crate::desktop::browser::open_url;
use crate::events::{emit, repaint, toast, AppEvent};
use crate::export::reveal_exported;
use crate::i18n::{t, tr};
use crate::kiro::cli_env::{kiro_cli_env_status, remove_kiro_cli_env, write_kiro_cli_env};
use crate::proxy::clients::install::{
    clear_custom_path, pick_dialog_options, reset_install_cache, save_custom_path,
};
use crate::proxy::clients::{
    apply_proxy_client, open_proxy_client, proxy_client_states, restore_proxy_client,
    ClientApplyInfo,
};
use crate::proxy::{
    apply_proxy_config, clear_proxy_logs, clear_proxy_usage, generate_proxy_key,
    get_client_connection_map, list_proxy_keys, proxy_logs, proxy_models, proxy_status,
    proxy_usage, refresh_proxy_models, reset_proxy_stats, start_proxy, stop_proxy,
};
use crate::runtime::spawn;
use crate::store::{
    get_account_data_arc, get_key_data_arc, get_proxy_config, get_settings, save_proxy_config,
};
use crate::types::{
    group_ids_of_account, group_ids_of_key, is_account_trashed, is_key_trashed, Account,
    KiroCliEnvStatus, KiroModelInfo, ProxyAccountUsage, ProxyClientConnection, ProxyClientState,
    ProxyConfig, ProxyLogEntry, ProxyModelCache, ProxyStatus, FALLBACK_MODEL_IDS,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, display_note, endpoint_name, format_bytes,
    format_checked_at, format_credits, format_full_datetime, format_log_time, format_rate,
    mask_email, mask_key,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{ProxyModalRequest, UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_switch_sized, ant_tag, chip_toggle, hover_shadow, modal_window, section_card,
    strong, BtnKind, BtnSize, TagColor,
};
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Rect,
    RichText, Sense, Shadow, Shape, Stroke, Vec2,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

const LOG_LIMIT: usize = 300;
const LOG_PAGE_SIZE: usize = 20;
const PROGRESS_LINE_LIMIT: usize = 200;

const KEEP_ALIVE_MIN_SEC: u64 = 1;
const KEEP_ALIVE_MAX_SEC: u64 = 600;
const HEARTBEAT_MIN_SEC: u64 = 5;
const HEARTBEAT_MAX_SEC: u64 = 120;
const PAYLOAD_LIMIT_MIN_KB: u64 = 256;
const PAYLOAD_LIMIT_MAX_KB: u64 = 204_800;

const FORM_LABEL_W: f32 = 76.0;
const FORM_GAP: f32 = 8.0;
const FORM_INDENT: f32 = FORM_LABEL_W + FORM_GAP; // 84px

#[derive(Clone, Copy)]
struct ClientMeta {
    target: &'static str,
    name: &'static str,
    vendor: &'static str,
    site: &'static str,
    restart_hint: &'static str,
    is_cli: bool,
}

const CLIENT_METAS: &[ClientMeta] = &[
    ClientMeta {
        target: "claudeCode",
        name: "Claude Code CLI",
        vendor: "Anthropic",
        site: "https://claude.com/product/claude-code",
        restart_hint: "退出当前会话后重新运行 claude 即可生效。",
        is_cli: true,
    },
    ClientMeta {
        target: "codex",
        name: "Codex CLI",
        vendor: "OpenAI",
        site: "https://developers.openai.com/codex/cli",
        restart_hint: "退出当前 codex 会话后重新启动即可生效。",
        is_cli: true,
    },
    ClientMeta {
        target: "deepseek",
        name: "DeepSeek Harness Web",
        vendor: "DeepSeek",
        site: "https://github.com/deepseek-ai/deepseek-harness",
        restart_hint: "退出正在运行的 dsh web 后用下面这条命令重新启动即可生效，或直接点下方按钮打开终端运行。",
        is_cli: true,
    },
    ClientMeta {
        target: "claudeApp",
        name: "Claude Code",
        vendor: "Anthropic",
        site: "https://claude.ai/download",
        restart_hint: "3P 配置只在启动时读取，需要完全退出后重新打开。",
        is_cli: false,
    },
    ClientMeta {
        target: "codexApp",
        name: "Codex",
        vendor: "OpenAI",
        site: "https://openai.com/codex",
        restart_hint: "配置只在启动时读取，需要完全退出后重新打开。",
        is_cli: false,
    },
    ClientMeta {
        target: "deepseekApp",
        name: "DeepSeek Harness",
        vendor: "DeepSeek",
        site: "https://deepseek.com/harness",
        restart_hint: "桌面版会自动热重载这份配置，一般无需重启；没生效再用下面的按钮重启。",
        is_cli: false,
    },
    ClientMeta {
        target: "kiroIde",
        name: "Kiro IDE",
        vendor: "AWS",
        site: "https://kiro.dev/",
        restart_hint: "重启 Kiro IDE 后生效；模型列表将指向本地反代。",
        is_cli: false,
    },
    ClientMeta {
        target: "cursor",
        name: "Cursor",
        vendor: "Anysphere",
        site: "https://cursor.com",
        restart_hint: "配置只在启动时读取，需要完全退出后重新打开。",
        is_cli: false,
    },
    ClientMeta {
        target: "vscode",
        name: "VS Code",
        vendor: "Microsoft",
        site: "https://code.visualstudio.com",
        restart_hint: "在 Chat 的模型选择器里选带 Kiro 前缀的模型即可；没出现就重启一下 VS Code。",
        is_cli: false,
    },
    ClientMeta {
        target: "workbuddy",
        name: "WorkBuddy",
        vendor: "Tencent",
        site: "https://www.workbuddy.cn",
        restart_hint: "WorkBuddy 会自动重新加载，在模型选择器里选带 Kiro 前缀的模型即可；没出现就重启一下。",
        is_cli: false,
    },
    ClientMeta {
        target: "qoder",
        name: "Qoder CN",
        vendor: "Alibaba",
        site: "https://qoder.com.cn",
        restart_hint: "重启 Qoder CN 后，在模型选择器里选带 Kiro 前缀的模型即可；需要已登录且账号允许使用自定义模型。",
        is_cli: false,
    },
    ClientMeta {
        target: "zcode",
        name: "ZCode",
        vendor: "Z.ai",
        site: "https://zcode.z.ai",
        restart_hint: "ZCode 会自动重新加载，在模型选择器的「Kiro Manager Lite」供应商下选模型即可；没出现就重启一下。",
        is_cli: false,
    },
    ClientMeta {
        target: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot AI",
        site: "https://www.kimi.com/code",
        restart_hint: "配置只在启动时读取，重启 Kimi Code 后在模型选择器里选带 Kiro 前缀的模型即可。",
        is_cli: false,
    },
];

fn client_meta(target: &str) -> &'static ClientMeta {
    CLIENT_METAS
        .iter()
        .find(|m| m.target == target)
        .unwrap_or(&CLIENT_METAS[0])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientActionKind {
    Apply,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptStage {
    Confirm,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone)]
struct ClientPromptState {
    target: String,
    action: ClientActionKind,
    stage: PromptStage,
    command: Option<String>,
    warning: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LogStateFilter {
    #[default]
    All,
    Active,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CliEnvShell {
    #[default]
    Zsh,
    Bash,
    PowerShell,
    Cmd,
}

impl CliEnvShell {
    fn platform_default() -> Self {
        if cfg!(target_os = "windows") {
            Self::PowerShell
        } else if cfg!(target_os = "macos") {
            Self::Zsh
        } else {
            Self::Bash
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Zsh => "macOS (zsh)",
            Self::Bash => "Linux (bash)",
            Self::PowerShell => "PowerShell",
            Self::Cmd => "cmd",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Zsh => "追加到 ~/.zshrc（macOS 默认终端）。撤销：删掉 ~/.zshrc 里这一行",
            Self::Bash => "追加到 ~/.bashrc（多数 Linux 发行版默认终端）。撤销：删掉 ~/.bashrc 里这一行",
            Self::PowerShell => {
                "写入 Windows 用户环境变量，PowerShell 与 cmd 都能读到。撤销：把第一行的 Key 换成 $null 再执行"
            }
            Self::Cmd => {
                "写入 Windows 用户环境变量，cmd 与 PowerShell 都能读到。撤销：在「编辑账户的环境变量」里删掉 KIRO_API_KEY"
            }
        }
    }

    fn command(self, key: &str) -> String {
        match self {
            Self::Zsh => format!("echo 'export KIRO_API_KEY={key}' >> ~/.zshrc\nsource ~/.zshrc"),
            Self::Bash => format!("echo 'export KIRO_API_KEY={key}' >> ~/.bashrc\nsource ~/.bashrc"),
            Self::PowerShell => format!(
                "[Environment]::SetEnvironmentVariable('KIRO_API_KEY', '{key}', 'User')\n$env:KIRO_API_KEY = '{key}'"
            ),
            Self::Cmd => format!("setx KIRO_API_KEY {key}\nset KIRO_API_KEY={key}"),
        }
    }
}

#[derive(Default)]
struct ProxyAsyncInbox {
    start_stop_done: Option<Result<ProxyStatus, String>>,
    config_applied: Option<(ProxyConfig, Result<ProxyStatus, String>)>,
    clients_loaded: Option<Vec<ProxyClientState>>,
    models_refreshed: Option<(bool, Result<ProxyModelCache, String>)>,
    client_action_done: Option<(String, ClientActionKind, Result<Vec<ProxyClientState>, String>)>,
    path_pick_done: Option<(String, Result<(), String>)>,
    open_client_done: Option<(String, Result<(), String>)>,
    regen_key_done: Option<Result<ProxyConfig, String>>,
    extra_key_count: Option<usize>,
    cli_env_status: Option<Result<KiroCliEnvStatus, String>>,
    cli_env_action_msg: Option<&'static str>,
}

pub struct ProxyViewState {
    initialized: bool,
    config: ProxyConfig,
    status: ProxyStatus,
    logs: Vec<ProxyLogEntry>,
    usage: Vec<ProxyAccountUsage>,
    clients: Vec<ProxyClientState>,
    client_connections: HashMap<String, ProxyClientConnection>,
    models: Option<ProxyModelCache>,
    extra_key_count: usize,

    // 风险条 & 展开状态
    risk_open: bool,
    cli_env_open: bool,

    // 下拉弹层状态
    pool_dropdown_open: bool,
    model_dropdown_open: bool,
    cascader_hover_model: Option<String>,

    // 密钥明文切换与确认框
    key_revealed: bool,
    start_confirm_open: bool,
    regen_confirm_open: bool,

    // 监听地址弹窗
    listen_open: bool,
    listen_allow_lan: bool,
    listen_port_buf: String,

    // 参数表单搜索/输入缓冲
    model_search: String,
    member_search: String,
    max_retries_buf: String,
    retry_delay_buf: String,
    keep_alive_buf: String,
    heartbeat_buf: String,
    payload_limit_buf: String,

    // 异步忙状态
    server_busy: bool,
    clients_loading: bool,
    models_loading: bool,
    regenerating: bool,
    launching_client: bool,

    // 客户端详情 & 操作引导
    client_detail_target: Option<String>,
    client_prompt: Option<ClientPromptState>,
    progress_target: Option<String>,
    progress_lines: Vec<String>,

    // Kiro CLI 环境变量
    kiro_cli_env: Option<KiroCliEnvStatus>,
    kiro_cli_key_input: String,
    kiro_cli_key_revealed: bool,
    kiro_cli_busy: bool,
    kiro_cli_shell: CliEnvShell,

    // 日志搜索/筛选/分页/详情
    log_search: String,
    log_filter: LogStateFilter,
    log_page: usize,
    selected_log_id: Option<u64>,

    inbox: Arc<Mutex<ProxyAsyncInbox>>,
}

impl Default for ProxyViewState {
    fn default() -> Self {
        Self {
            initialized: false,
            config: ProxyConfig::default(),
            status: ProxyStatus::default(),
            logs: Vec::new(),
            usage: Vec::new(),
            clients: Vec::new(),
            client_connections: HashMap::new(),
            models: None,
            extra_key_count: 0,
            risk_open: true,
            cli_env_open: false,
            pool_dropdown_open: false,
            model_dropdown_open: false,
            cascader_hover_model: None,
            key_revealed: false,
            start_confirm_open: false,
            regen_confirm_open: false,
            listen_open: false,
            listen_allow_lan: false,
            listen_port_buf: "8990".to_string(),
            model_search: String::new(),
            member_search: String::new(),
            max_retries_buf: "3".to_string(),
            retry_delay_buf: "500".to_string(),
            keep_alive_buf: "60".to_string(),
            heartbeat_buf: "15".to_string(),
            payload_limit_buf: "153600".to_string(),
            server_busy: false,
            clients_loading: false,
            models_loading: false,
            regenerating: false,
            launching_client: false,
            client_detail_target: None,
            client_prompt: None,
            progress_target: None,
            progress_lines: Vec::new(),
            kiro_cli_env: None,
            kiro_cli_key_input: String::new(),
            kiro_cli_key_revealed: false,
            kiro_cli_busy: false,
            kiro_cli_shell: CliEnvShell::platform_default(),
            log_search: String::new(),
            log_filter: LogStateFilter::All,
            log_page: 0,
            selected_log_id: None,
            inbox: Arc::new(Mutex::new(ProxyAsyncInbox::default())),
        }
    }
}

impl ProxyViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::ProxyStatusChanged(next) => {
                let prev_key = self.config.api_key.clone();
                let prev_port = self.config.port;
                self.status = next.clone();
                self.config = get_proxy_config();
                self.client_connections = get_client_connection_map();
                self.sync_numeric_buffers();
                if self.initialized
                    && (self.config.api_key != prev_key || self.config.port != prev_port)
                {
                    self.refresh_extra_key_count();
                    self.trigger_load_clients(false);
                }
            }
            AppEvent::ProxyLogUpdated(maybe_entry) => match maybe_entry {
                None => {
                    self.logs.clear();
                    self.log_page = 0;
                }
                Some(entry) => {
                    if let Some(slot) = self.logs.iter_mut().find(|e| e.id == entry.id) {
                        *slot = entry.clone();
                    } else {
                        self.logs.insert(0, entry.clone());
                        if self.logs.len() > LOG_LIMIT {
                            self.logs.truncate(LOG_LIMIT);
                        }
                    }
                }
            },
            AppEvent::RelayStatusChanged(_) => {
                self.client_connections = get_client_connection_map();
            }
            AppEvent::ProxyClientProgress { target, line } => {
                if self.progress_target.as_deref() != Some(target.as_str()) {
                    self.progress_target = Some(target.clone());
                    self.progress_lines.clear();
                }
                self.progress_lines.push(line.clone());
                if self.progress_lines.len() > PROGRESS_LINE_LIMIT {
                    let drop_n = self.progress_lines.len() - PROGRESS_LINE_LIMIT;
                    self.progress_lines.drain(..drop_n);
                }
            }
            _ => {}
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        if !self.initialized {
            self.initialized = true;
            self.reload_sync_state();
            self.trigger_load_clients(false);
            self.trigger_load_cli_env();
            if self.models.is_none() && !get_account_data_arc().accounts.is_empty() {
                self.trigger_refresh_models(true);
            }
        }

        self.drain_inbox();
        self.clean_deleted_pool_selections();

        let palette = shared.palette;
        self.render_risk_banner(ui, palette);
        ui.add_space(16.0);
        self.render_status_card(ui, shared);
        ui.add_space(16.0);
        self.render_config_card(ui, palette);
        ui.add_space(16.0);
        self.render_clients_card(ui, palette);
        ui.add_space(16.0);
        self.render_logs_card(ui, palette);
        if !self.usage.is_empty() {
            ui.add_space(16.0);
            self.render_usage_card(ui, palette);
        }
        ui.add_space(16.0);
        self.render_kiro_cli_env_card(ui, palette);

        let ctx = ui.ctx().clone();
        self.render_listen_modal(&ctx, palette);
        self.render_start_confirm_modal(&ctx, palette);
        self.render_regen_confirm_modal(&ctx, palette);
        self.render_client_detail_modal(&ctx, palette);
        self.render_client_prompt_modal(&ctx, palette);
        self.render_log_detail_modal(&ctx, palette);
    }

    fn reload_sync_state(&mut self) {
        self.config = get_proxy_config();
        self.status = proxy_status();
        self.logs = proxy_logs();
        self.usage = proxy_usage();
        self.models = proxy_models();
        self.client_connections = get_client_connection_map();
        self.sync_numeric_buffers();
        self.refresh_extra_key_count();
    }

    fn sync_numeric_buffers(&mut self) {
        self.max_retries_buf = self.config.max_retries.to_string();
        self.retry_delay_buf = self.config.retry_delay_ms.to_string();
        self.keep_alive_buf = self.config.upstream_keep_alive_sec.to_string();
        self.heartbeat_buf = self.config.heartbeat_interval_sec.to_string();
        self.payload_limit_buf = self.config.payload_limit_kb.to_string();
    }

    fn refresh_extra_key_count(&mut self) {
        self.extra_key_count = list_proxy_keys()
            .into_iter()
            .filter(|k| !k.is_default.unwrap_or(false))
            .count();
    }

    fn drain_inbox(&mut self) {
        let (
            start_stop_done,
            config_applied,
            clients_loaded,
            models_refreshed,
            client_action_done,
            path_pick_done,
            open_client_done,
            regen_key_done,
            extra_key_count,
            cli_env_status,
            cli_env_action_msg,
        ) = {
            let mut g = self.inbox.lock().unwrap();
            (
                g.start_stop_done.take(),
                g.config_applied.take(),
                g.clients_loaded.take(),
                g.models_refreshed.take(),
                g.client_action_done.take(),
                g.path_pick_done.take(),
                g.open_client_done.take(),
                g.regen_key_done.take(),
                g.extra_key_count.take(),
                g.cli_env_status.take(),
                g.cli_env_action_msg.take(),
            )
        };

        if let Some(res) = start_stop_done {
            self.server_busy = false;
            match res {
                Ok(st) => {
                    let was_running = st.running;
                    self.status = st;
                    if was_running {
                        toast("success", format!("本地反代已启动：{}", self.base_url()));
                    } else {
                        toast("success", "本地反代已停止");
                    }
                }
                Err(e) => toast("error", format!("操作失败：{e}")),
            }
        }

        if let Some((cfg, res)) = config_applied {
            self.config = cfg;
            self.sync_numeric_buffers();
            match res {
                Ok(st) => self.status = st,
                Err(e) => toast("error", format!("应用配置失败：{e}")),
            }
        }

        if let Some(list) = clients_loaded {
            self.clients_loading = false;
            self.clients = list;
            self.client_connections = get_client_connection_map();
        }

        if let Some((silent, res)) = models_refreshed {
            self.models_loading = false;
            match res {
                Ok(cache) => {
                    let count = cache.models.len();
                    self.models = Some(cache);
                    self.reconcile_effort_after_models_refresh();
                    if !silent {
                        toast("success", format!("已拉取 {count} 个模型"));
                    }
                }
                Err(e) => {
                    if !silent {
                        toast("error", format!("拉取模型失败：{e}"));
                    }
                }
            }
        }

        if let Some((target, action, res)) = client_action_done {
            match res {
                Ok(list) => {
                    self.clients = list;
                    self.client_connections = get_client_connection_map();
                    let state = self.clients.iter().find(|c| c.target == target);
                    self.client_prompt = Some(ClientPromptState {
                        target,
                        action,
                        stage: PromptStage::Done,
                        command: if action == ClientActionKind::Apply {
                            state.and_then(|s| s.command.clone())
                        } else {
                            None
                        },
                        warning: state.and_then(|s| s.warning.clone()),
                        error: None,
                    });
                }
                Err(err) => {
                    self.trigger_load_clients(false);
                    self.client_prompt = Some(ClientPromptState {
                        target,
                        action,
                        stage: PromptStage::Failed,
                        command: None,
                        warning: None,
                        error: Some(err),
                    });
                }
            }
        }

        if let Some((target, res)) = path_pick_done {
            match res {
                Ok(()) => {
                    toast("success", format!("已设置 {} 的安装位置", client_meta(&target).name));
                    self.trigger_load_clients(true);
                }
                Err(e) => toast("error", format!("设置失败：{e}")),
            }
        }

        if let Some((target, res)) = open_client_done {
            self.launching_client = false;
            match res {
                Ok(()) => {
                    toast("success", format!("{} 已启动", client_meta(&target).name));
                    self.client_prompt = None;
                    self.client_detail_target = None;
                }
                Err(e) => toast("error", format!("启动失败：{e}")),
            }
        }

        if let Some(res) = regen_key_done {
            self.regenerating = false;
            match res {
                Ok(cfg) => {
                    self.config = cfg;
                    toast("success", "API Key 已重新生成");
                    self.trigger_load_clients(false);
                }
                Err(e) => toast("error", format!("生成失败：{e}")),
            }
        }

        if let Some(cnt) = extra_key_count {
            self.extra_key_count = cnt;
        }

        if let Some(res) = cli_env_status {
            self.kiro_cli_busy = false;
            match res {
                Ok(st) => {
                    self.kiro_cli_env = Some(st);
                    if let Some(msg) = cli_env_action_msg {
                        toast("success", msg);
                    }
                }
                Err(e) => toast("error", format!("操作失败：{e}")),
            }
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.config.port)
    }

    fn openai_base_url(&self) -> String {
        format!("{}/v1", self.base_url())
    }

    fn build_apply_info(cfg: &ProxyConfig) -> ClientApplyInfo {
        let models = proxy_models()
            .map(|c| c.models)
            .unwrap_or_else(|| {
                FALLBACK_MODEL_IDS
                    .iter()
                    .map(|&id| KiroModelInfo {
                        model_id: id.to_string(),
                        ..Default::default()
                    })
                    .collect()
            });
        ClientApplyInfo {
            base_url: format!("http://127.0.0.1:{}", cfg.port),
            api_key: cfg.api_key.clone(),
            model: cfg.default_model.clone(),
            effort: cfg.default_effort.clone(),
            models,
        }
    }

    fn patch_config(&mut self, patch_val: Value, reload_clients: bool) {
        let saved = save_proxy_config(patch_val);
        self.config = saved.clone();
        self.sync_numeric_buffers();
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = apply_proxy_config(saved.clone()).await;
            if reload_clients {
                let info = Self::build_apply_info(&saved);
                let clients = proxy_client_states(&info).await;
                let mut g = inbox.lock().unwrap();
                g.clients_loaded = Some(clients);
            }
            inbox.lock().unwrap().config_applied = Some((saved, res));
            repaint();
        });
    }

    fn change_pool(&mut self, patch_val: Value) {
        self.patch_config(patch_val, true);
        let scope = self.scope_ids();
        if scope.is_empty() {
            return;
        }
        let cache_matches = self
            .models
            .as_ref()
            .is_some_and(|c| scope.iter().any(|id| id == &c.account_id));
        if !cache_matches {
            self.trigger_refresh_models(true);
        }
    }

    fn trigger_load_clients(&mut self, fresh: bool) {
        self.clients_loading = true;
        let info = Self::build_apply_info(&self.config);
        let inbox = self.inbox.clone();
        spawn(async move {
            if fresh {
                reset_install_cache();
            }
            let list = proxy_client_states(&info).await;
            inbox.lock().unwrap().clients_loaded = Some(list);
            repaint();
        });
    }

    fn trigger_refresh_models(&mut self, silent: bool) {
        if self.models_loading {
            return;
        }
        self.models_loading = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = refresh_proxy_models().await;
            inbox.lock().unwrap().models_refreshed = Some((silent, res));
            repaint();
        });
    }

    fn trigger_load_cli_env(&mut self) {
        self.kiro_cli_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let st = kiro_cli_env_status().await;
            let mut g = inbox.lock().unwrap();
            g.cli_env_status = Some(Ok(st));
            g.cli_env_action_msg = None;
            repaint();
        });
    }

    fn start_proxy_now(&mut self) {
        if self.server_busy {
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = start_proxy().await;
            inbox.lock().unwrap().start_stop_done = Some(res);
            repaint();
        });
    }

    fn stop_proxy_now(&mut self) {
        if self.server_busy {
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let st = stop_proxy();
            inbox.lock().unwrap().start_stop_done = Some(Ok(st));
            repaint();
        });
    }

    fn do_regenerate_default_key(&mut self) {
        if self.regenerating {
            return;
        }
        self.regenerating = true;
        let new_key = generate_proxy_key();
        let saved = save_proxy_config(json!({ "apiKey": new_key }));
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = apply_proxy_config(saved.clone()).await.map(|_| saved);
            inbox.lock().unwrap().regen_key_done = Some(res);
            repaint();
        });
    }

    fn available_models(&self) -> Vec<KiroModelInfo> {
        let mut list = self
            .models
            .as_ref()
            .map(|c| c.models.clone())
            .unwrap_or_else(|| {
                FALLBACK_MODEL_IDS
                    .iter()
                    .map(|&id| KiroModelInfo {
                        model_id: id.to_string(),
                        ..Default::default()
                    })
                    .collect()
            });
        if !list.iter().any(|m| m.model_id == self.config.default_model) {
            list.push(KiroModelInfo {
                model_id: self.config.default_model.clone(),
                model_name: Some(format!("{}（当前账号不可用）", self.config.default_model)),
                ..Default::default()
            });
        }
        list
    }

    fn model_label(m: &KiroModelInfo) -> String {
        let base = match m.model_name.as_deref() {
            Some(n) if !n.is_empty() && n != m.model_id => format!("{n}（{}）", m.model_id),
            _ => m.model_id.clone(),
        };
        let rate = format_rate(m.rate);
        if rate.is_empty() {
            base
        } else {
            format!("{base} {rate}")
        }
    }

    fn reconcile_effort_after_models_refresh(&mut self) {
        let models = self.available_models();
        let selected = models
            .iter()
            .find(|m| m.model_id == self.config.default_model);
        let Some(effort) = selected.and_then(|m| m.effort.as_ref()) else {
            if !self.config.default_effort.is_empty() {
                self.patch_config(json!({ "defaultEffort": "" }), true);
            }
            return;
        };
        if effort.options.is_empty() {
            if !self.config.default_effort.is_empty() {
                self.patch_config(json!({ "defaultEffort": "" }), true);
            }
            return;
        }
        if !self.config.default_effort.is_empty()
            && effort.options.contains(&self.config.default_effort)
        {
            return;
        }
        let next_effort = effort.default.clone().unwrap_or_default();
        if next_effort != self.config.default_effort {
            self.patch_config(json!({ "defaultEffort": next_effort }), true);
        }
    }

    fn clean_deleted_pool_selections(&mut self) {
        let is_key = self.config.account_source == "apiKey";
        if is_key {
            let kd = get_key_data_arc();
            if kd.keys.is_empty() {
                return;
            }
            let live_groups: HashSet<&str> = kd
                .groups
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|g| g.id.as_str())
                .collect();
            let live_ids: HashSet<&str> = kd.keys.iter().map(|k| k.id.as_str()).collect();
            let next_groups: Vec<String> = self
                .config
                .key_group_ids
                .iter()
                .filter(|id| live_groups.contains(id.as_str()))
                .cloned()
                .collect();
            let next_ids: Vec<String> = self
                .config
                .key_ids
                .iter()
                .filter(|id| live_ids.contains(id.as_str()))
                .cloned()
                .collect();
            if next_groups.len() != self.config.key_group_ids.len()
                || next_ids.len() != self.config.key_ids.len()
            {
                self.patch_config(
                    json!({ "keyGroupIds": next_groups, "keyIds": next_ids }),
                    false,
                );
            }
        } else {
            let ad = get_account_data_arc();
            if ad.accounts.is_empty() {
                return;
            }
            let live_groups: HashSet<&str> = ad
                .groups
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|g| g.id.as_str())
                .collect();
            let live_ids: HashSet<&str> = ad.accounts.iter().map(|a| a.id.as_str()).collect();
            let next_groups: Vec<String> = self
                .config
                .group_ids
                .iter()
                .filter(|id| live_groups.contains(id.as_str()))
                .cloned()
                .collect();
            let next_ids: Vec<String> = self
                .config
                .account_ids
                .iter()
                .filter(|id| live_ids.contains(id.as_str()))
                .cloned()
                .collect();
            if next_groups.len() != self.config.group_ids.len()
                || next_ids.len() != self.config.account_ids.len()
            {
                self.patch_config(
                    json!({ "groupIds": next_groups, "accountIds": next_ids }),
                    false,
                );
            }
        }
    }

    fn scope_ids(&self) -> Vec<String> {
        let is_key = self.config.account_source == "apiKey";
        if is_key {
            let kd = get_key_data_arc();
            let live: Vec<_> = kd.keys.iter().filter(|k| !is_key_trashed(k)).collect();
            match self.config.account_mode.as_str() {
                "group" => {
                    let gs: HashSet<&str> =
                        self.config.key_group_ids.iter().map(String::as_str).collect();
                    live.into_iter()
                        .filter(|k| {
                            group_ids_of_key(k)
                                .iter()
                                .any(|gid| gs.contains(gid.as_str()))
                        })
                        .map(|k| k.id.clone())
                        .collect()
                }
                "selected" => {
                    let ids: HashSet<&str> =
                        self.config.key_ids.iter().map(String::as_str).collect();
                    live.into_iter()
                        .filter(|k| ids.contains(k.id.as_str()))
                        .map(|k| k.id.clone())
                        .collect()
                }
                _ => live.into_iter().map(|k| k.id.clone()).collect(),
            }
        } else {
            let ad = get_account_data_arc();
            let live: Vec<&Account> = ad
                .accounts
                .iter()
                .filter(|a| !is_account_trashed(a))
                .collect();
            match self.config.account_mode.as_str() {
                "group" => {
                    let gs: HashSet<&str> =
                        self.config.group_ids.iter().map(String::as_str).collect();
                    live.into_iter()
                        .filter(|a| {
                            group_ids_of_account(a)
                                .iter()
                                .any(|gid| gs.contains(gid.as_str()))
                        })
                        .map(|a| a.id.clone())
                        .collect()
                }
                "selected" => {
                    let ids: HashSet<&str> =
                        self.config.account_ids.iter().map(String::as_str).collect();
                    live.into_iter()
                        .filter(|a| ids.contains(a.id.as_str()))
                        .map(|a| a.id.clone())
                        .collect()
                }
                _ => live.into_iter().map(|a| a.id.clone()).collect(),
            }
        }
    }

    // ============ 1. 风险提示 (a-alert type="error") ============

    fn render_risk_banner(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let (bg, border, _) = palette.tag(TagColor::Error);
        Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(CornerRadius::same(10))
            .shadow(Shadow::NONE)
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Ant Alert Error solid circle icon with '!'
                    let icon_sz = if self.risk_open { 20.0 } else { 16.0 };
                    let (icon_r, _) = ui.allocate_exact_size(Vec2::splat(icon_sz), Sense::hover());
                    if ui.is_rect_visible(icon_r) {
                        let p = ui.painter();
                        p.circle_filled(icon_r.center(), icon_sz * 0.48, palette.danger);
                        p.text(
                            icon_r.center() + vec2(0.0, -0.5),
                            egui::Align2::CENTER_CENTER,
                            "!",
                            FontId::new(icon_sz * 0.68, FontFamily::Name("bold".into())),
                            Color32::WHITE,
                        );
                    }
                    ui.add_space(4.0);
                    ui.label(
                        strong("反代有风险，使用需谨慎", if self.risk_open { 15.0 } else { 14.0 })
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let toggle_lbl = if self.risk_open { "收起" } else { "展开" };
                        let font = FontId::proportional(12.0);
                        let galley = ui
                            .painter()
                            .layout_no_wrap(toggle_lbl.to_string(), font, palette.primary);
                        let total_w = galley.size().x + 18.0;
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(total_w, 22.0), Sense::click());
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if ui.is_rect_visible(rect) {
                            let col = if resp.hovered() {
                                palette.primary_hover
                            } else {
                                palette.primary
                            };
                            ui.painter().galley(
                                pos2(rect.min.x + 2.0, rect.center().y - galley.size().y * 0.5),
                                galley,
                                col,
                            );
                            let cx = rect.max.x - 7.0;
                            let cy = rect.center().y;
                            let chev = if self.risk_open {
                                vec![pos2(cx - 3.5, cy + 1.5), pos2(cx, cy - 2.0), pos2(cx + 3.5, cy + 1.5)]
                            } else {
                                vec![pos2(cx - 3.5, cy - 1.5), pos2(cx, cy + 2.0), pos2(cx + 3.5, cy - 1.5)]
                            };
                            ui.painter().add(Shape::line(chev, Stroke::new(1.3, col)));
                        }
                        if resp.clicked() {
                            self.risk_open = !self.risk_open;
                        }
                    });
                });

                if self.risk_open {
                    ui.add_space(6.0);
                    let indent_x = 28.0;
                    let items = [
                        ("1、", "账号风险", "反代把 Kiro 的内部对话接口包装成 Anthropic / OpenAI 协议给第三方客户端用，属于非官方用法，可能违反服务条款。请求量、并发、模型全由客户端决定，异常流量容易触发风控，账号有被限流甚至封禁的可能，账号池里的其他账号也会被连带牵扯。"),
                        ("2、", "额度风险", "调用消耗的是你自己账号的积分。agent 类客户端会自动多轮调用、反复读写文件与联网搜索，一次任务就可能烧掉大量额度。"),
                        ("3、", "暴露风险", "服务默认只监听本机。关掉 API Key 校验后本机任何程序都能白用你的额度；把监听地址改成 0.0.0.0 后，同一网络下的任意设备都能直接调用，务必保持校验开启。"),
                        ("4、", "数据风险", "客户端发出的全部内容（源码、配置、密钥等敏感信息）都会原样转发给上游，请求元信息（模型、账号、token 数、内容类型）会留在本地日志里。"),
                        ("5、", "配置风险", "一键接入会改写客户端的本地配置文件。本应用会先完整备份、支持一键还原，但仍建议你自己也留一份。"),
                    ];
                    for (idx, (num, title, body)) in items.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(2.0);
                        }
                        ui.horizontal_top(|ui| {
                            ui.add_space(indent_x);
                            ui.allocate_ui(Vec2::new(20.0, 18.0), |ui| {
                                ui.label(strong(*num, 12.0).color(palette.text_primary));
                            });
                            let mut job = egui::text::LayoutJob::default();
                            job.append(
                                title,
                                0.0,
                                egui::TextFormat {
                                    font_id: FontId::new(12.0, FontFamily::Name("bold".into())),
                                    color: palette.text_primary,
                                    ..Default::default()
                                },
                            );
                            job.append(
                                &format!("：{body}"),
                                0.0,
                                egui::TextFormat {
                                    font_id: FontId::proportional(12.0),
                                    color: palette.text_primary,
                                    ..Default::default()
                                },
                            );
                            ui.add(egui::Label::new(job).wrap());
                        });
                    }
                }
            });
    }

    // ============ 2. 状态与地址/Key 卡 ============

    fn render_status_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let palette = shared.palette;
        let active_conns = self
            .logs
            .iter()
            .filter(|e| e.state == "pending" || e.state == "streaming")
            .count();

        section_card(ui, palette, |ui| {
            // 顶部主行：左（标题+描述）与右（主操作按钮），严格分离宽度避免重叠
            let total_w = ui.available_width();
            let btn_reserve = 112.0;
            let gap = 16.0;
            let left_w = (total_w - btn_reserve - gap).max(200.0);

            ui.horizontal_top(|ui| {
                ui.allocate_ui(Vec2::new(left_w, 0.0), |ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            paint_icon(ui.painter(), ir, Icon::CloudServer, palette.primary);
                            ui.label(strong("本地反代", 16.0).color(palette.text_primary));
                            if self.status.running {
                                ant_tag(ui, palette, "运行中", TagColor::Success);
                            } else {
                                ant_tag(ui, palette, "未启动", TagColor::Default);
                            }
                            if active_conns > 0 {
                                ant_tag(
                                    ui,
                                    palette,
                                    &format!("活跃连接 {active_conns}"),
                                    TagColor::Processing,
                                );
                            }
                            if let Some(ref err) = self.status.error {
                                ant_tag(ui, palette, err, TagColor::Error);
                            }
                        });
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "把账号池转成 OpenAI / Anthropic / Gemini 兼容的模型接口，自动选号与失败换号、托管联网搜索，流式、工具调用、图片与推理完整转换，Claude Code、Codex、Cursor 等客户端可一键接入。",
                            )
                            .size(13.0)
                            .color(palette.text_primary),
                        );
                    });
                });

                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    if self.status.running {
                        let lbl = if self.server_busy { "停止中…" } else { "关闭反代" };
                        if ant_solid_danger_btn(ui, palette, lbl, !self.server_busy, Some(Icon::Power))
                            .clicked()
                        {
                            self.stop_proxy_now();
                        }
                    } else {
                        let lbl = if self.server_busy { "启动中…" } else { "启动反代" };
                        ui.add_enabled_ui(!self.server_busy, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                lbl,
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Power),
                            )
                            .clicked()
                            {
                                self.start_confirm_open = true;
                            }
                        });
                    }
                });
            });

            ui.add_space(14.0);
            paint_hairline_divider(ui, palette.border);
            ui.add_space(14.0);

            ui.columns(2, |cols| {
                // 左列：本地反代 URL
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(&mut cols[0], |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("本地反代 URL")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                            if self.config.allow_lan {
                                ant_tag(ui, palette, "局域网可访问", TagColor::Warning);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                if inline_link(ui, palette, "修改地址", 12.0, true).clicked() {
                                    self.listen_allow_lan = self.config.allow_lan;
                                    self.listen_port_buf = self.config.port.to_string();
                                    self.listen_open = true;
                                }
                                if inline_link(ui, palette, "API 端点", 12.0, true).clicked() {
                                    shared.push(UiAction::OpenProxyModal(ProxyModalRequest::Endpoints));
                                }
                            });
                        });

                        ui.add_space(6.0);
                        let base = self.base_url();
                        let openai = self.openai_base_url();
                        let label_col_w = 142.0;

                        for (idx, (lbl, url)) in [
                            ("Anthropic 客户端 URL：", base),
                            ("OpenAI 客户端 URL：", openai),
                        ]
                        .iter()
                        .enumerate()
                        {
                            if idx > 0 {
                                ui.add_space(4.0);
                                paint_hairline_divider(ui, palette.border);
                                ui.add_space(4.0);
                            }
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(label_col_w, 18.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(*lbl)
                                                .size(12.0)
                                                .color(palette.text_muted),
                                        );
                                    },
                                );
                                ui.label(
                                    RichText::new(url)
                                        .font(FontId::new(12.5, FontFamily::Monospace))
                                        .color(palette.text_primary),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if inline_link(ui, palette, "复制", 12.0, true).clicked() {
                                        match copy_to_clipboard(url) {
                                            Ok(()) => toast("success", "地址已复制"),
                                            Err(e) => toast("error", e),
                                        }
                                    }
                                });
                            });
                        }
                    });

                // 右列：API Key
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(&mut cols[1], |ui| {
                        ui.set_min_height(86.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("API Key").size(12.0).color(palette.text_muted));
                            if self.extra_key_count > 0 {
                                ui.label(
                                    RichText::new(format!("另有 {} 个自定义 Key", self.extra_key_count))
                                        .size(11.0)
                                        .color(palette.text_muted),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                if inline_link(ui, palette, "管理 Key", 12.0, true).clicked() {
                                    shared.push(UiAction::OpenProxyModal(ProxyModalRequest::Keys));
                                }
                                let regen_lbl = if self.regenerating { "生成中…" } else { "重新生成" };
                                if inline_link(ui, palette, regen_lbl, 12.0, !self.regenerating)
                                    .clicked()
                                {
                                    if self.config.api_key.is_empty() {
                                        self.do_regenerate_default_key();
                                    } else {
                                        self.regen_confirm_open = true;
                                    }
                                }
                                let rev_lbl = if self.key_revealed { "隐藏" } else { "显示" };
                                if inline_link(
                                    ui,
                                    palette,
                                    rev_lbl,
                                    12.0,
                                    !self.config.api_key.is_empty(),
                                )
                                .clicked()
                                {
                                    self.key_revealed = !self.key_revealed;
                                }
                            });
                        });

                        ui.add_space(10.0);
                        if self.config.api_key.is_empty() {
                            ui.label(
                                RichText::new("未设置，点右上角「重新生成」生成一个")
                                    .size(12.5)
                                    .color(palette.text_muted),
                            );
                        } else {
                            let shown = if self.key_revealed {
                                self.config.api_key.clone()
                            } else {
                                mask_key(&self.config.api_key)
                            };
                            let resp = dashed_copy_text(
                                ui,
                                palette,
                                &shown,
                                13.5,
                                true,
                                palette.text_primary,
                            );
                            if resp.on_hover_text("点击复制完整 API Key").clicked() {
                                match copy_to_clipboard(&self.config.api_key) {
                                    Ok(()) => toast("success", "API Key 已复制"),
                                    Err(e) => toast("error", e),
                                }
                            }
                        }
                    });
            });
        });
    }

    // ============ 3. 参数配置卡 (<a-card title="参数">) ============

    fn render_config_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");
        let mask_acc_nick = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "nickname");
        let mask_key_val = settings.privacy_mode
            && settings.key_privacy_fields.iter().any(|f| f == "apiKey");
        let mask_key_email = settings.privacy_mode
            && settings.key_privacy_fields.iter().any(|f| f == "email");
        let mask_key_note = settings.privacy_mode
            && settings.key_privacy_fields.iter().any(|f| f == "note");

        ant_card_headered(
            ui,
            palette,
            "参数",
            "",
            |_| {},
            |ui| {
                let is_key_source = self.config.account_source == "apiKey";
                let source_noun = if is_key_source { "API Key" } else { "账号" };

                // 1. 账号来源
                form_field(ui, palette, "账号来源", |ui| {
                    if let Some(next) = ant_radio_button_group(
                        ui,
                        palette,
                        &[("account", "账户"), ("apiKey", "API Key")],
                        &self.config.account_source,
                    ) {
                        self.change_pool(json!({ "accountSource": next }));
                    }
                });
                form_hint(
                    ui,
                    palette,
                    if is_key_source {
                        "从「API Key」里取 Kiro API Key（ksk_）发请求"
                    } else {
                        "从「账号管理」里取账号发请求"
                    },
                    false,
                );

                ui.add_space(14.0);

                // 2. 使用策略
                let mode = self.config.account_mode.clone();
                let sel_lbl = format!("指定{source_noun}");
                let mut pool_trigger_rect: Option<Rect> = None;

                form_field(ui, palette, "使用策略", |ui| {
                    if let Some(next) = ant_radio_button_group(
                        ui,
                        palette,
                        &[
                            ("roundRobin", "轮询"),
                            ("group", "指定分组"),
                            ("selected", sel_lbl.as_str()),
                        ],
                        &mode,
                    ) {
                        self.change_pool(json!({ "accountMode": next }));
                        self.pool_dropdown_open = false;
                    }

                    if mode == "group" || mode == "selected" {
                        ui.add_space(4.0);
                        let box_w = if mode == "group" { 320.0 } else { 420.0 };
                        let chips_text = if mode == "group" {
                            self.selected_group_labels(is_key_source)
                        } else {
                            self.selected_member_labels(
                                is_key_source,
                                mask_acc_email,
                                mask_acc_nick,
                                mask_key_val,
                                mask_key_email,
                                mask_key_note,
                            )
                        };
                        let placeholder = if mode == "group" {
                            format!("选择{source_noun}分组")
                        } else {
                            format!("选择一个或多个{source_noun}")
                        };
                        let (rect, clicked, remove_idx) = ant_multi_select_box(
                            ui,
                            palette,
                            box_w,
                            &chips_text,
                            &placeholder,
                            self.pool_dropdown_open,
                        );
                        pool_trigger_rect = Some(rect);
                        if let Some(idx) = remove_idx {
                            if mode == "group" {
                                if is_key_source {
                                    let mut next = self.config.key_group_ids.clone();
                                    if idx < next.len() {
                                        next.remove(idx);
                                        self.change_pool(json!({ "keyGroupIds": next }));
                                    }
                                } else {
                                    let mut next = self.config.group_ids.clone();
                                    if idx < next.len() {
                                        next.remove(idx);
                                        self.change_pool(json!({ "groupIds": next }));
                                    }
                                }
                            } else if is_key_source {
                                let mut next = self.config.key_ids.clone();
                                if idx < next.len() {
                                    next.remove(idx);
                                    self.change_pool(json!({ "keyIds": next }));
                                }
                            } else {
                                let mut next = self.config.account_ids.clone();
                                if idx < next.len() {
                                    next.remove(idx);
                                    self.change_pool(json!({ "accountIds": next }));
                                }
                            }
                        } else if clicked {
                            self.pool_dropdown_open = !self.pool_dropdown_open;
                            self.model_dropdown_open = false;
                        }
                    } else {
                        self.pool_dropdown_open = false;
                    }
                });

                if self.pool_dropdown_open {
                    if let Some(trig_r) = pool_trigger_rect {
                        self.render_pool_dropdown(
                            ui.ctx(),
                            palette,
                            trig_r,
                            is_key_source,
                            &mode,
                            mask_acc_email,
                            mask_acc_nick,
                            mask_key_val,
                            mask_key_email,
                            mask_key_note,
                        );
                    }
                }

                let scope_count = self.scope_ids().len();
                form_hint(
                    ui,
                    palette,
                    &format!(
                        "当前参与轮询 {scope_count} 个{source_noun}，请求依次分给它们；{}",
                        if is_key_source {
                            "额度用尽的 Key 会排到最后"
                        } else {
                            "封禁与凭证失效的账号会自动跳过"
                        }
                    ),
                    false,
                );

                ui.add_space(14.0);

                // 3. 模型 (级联选择 + 刷新模型)
                let models = self.available_models();
                let current_model_info = models
                    .iter()
                    .find(|m| m.model_id == self.config.default_model)
                    .cloned();
                let current_model_display = {
                    let base = current_model_info
                        .as_ref()
                        .map(Self::model_label)
                        .unwrap_or_else(|| self.config.default_model.clone());
                    if self.config.default_effort.is_empty() {
                        base
                    } else {
                        format!("{base} / {}", self.config.default_effort)
                    }
                };

                let mut model_trig_rect: Option<Rect> = None;
                form_field(ui, palette, "模型", |ui| {
                    let avail = ui.available_width();
                    let picker_w = (avail - 120.0).clamp(220.0, 420.0);
                    let (rect, resp) = ant_select_box(
                        ui,
                        palette,
                        picker_w,
                        &current_model_display,
                        "选择模型与推理档位",
                        self.model_dropdown_open,
                    );
                    model_trig_rect = Some(rect);
                    if resp.clicked() && !self.models_loading {
                        self.model_dropdown_open = !self.model_dropdown_open;
                        self.pool_dropdown_open = false;
                        if self.model_dropdown_open {
                            self.cascader_hover_model = Some(self.config.default_model.clone());
                        }
                    }

                    ui.add_enabled_ui(!self.models_loading, |ui| {
                        let lbl = if self.models_loading { "刷新中…" } else { "刷新模型" };
                        if ant_button(
                            ui,
                            palette,
                            lbl,
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Refresh),
                        )
                        .on_hover_text("用当前选中的账号重新拉取模型列表")
                        .clicked()
                        {
                            self.trigger_refresh_models(false);
                        }
                    });
                });

                if self.model_dropdown_open {
                    if let Some(trig_r) = model_trig_rect {
                        self.render_model_cascader_popup(ui.ctx(), palette, trig_r, &models);
                    }
                }

                // 模型说明两行
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.allocate_exact_size(Vec2::new(FORM_INDENT, 1.0), Sense::hover());
                    ui.allocate_ui(Vec2::new(ui.available_width().max(100.0), 0.0), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                        if let Some(ref cache) = self.models {
                            let owner = &cache.account_email;
                            let is_mail = owner.contains('@');
                            let masked_owner = if is_mail {
                                mask_email(owner)
                            } else {
                                owner.clone()
                            };
                            ui.label(
                                RichText::new(format!("模型列表：{} 个，来自", cache.models.len()))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                            let copy_resp = dashed_copy_text(
                                ui,
                                palette,
                                &masked_owner,
                                12.0,
                                false,
                                palette.text_muted,
                            );
                            if copy_resp
                                .on_hover_text(if is_mail { "点击复制完整邮箱" } else { "点击复制" })
                                .clicked()
                            {
                                let _ = copy_to_clipboard(owner);
                                toast("success", if is_mail { "邮箱已复制" } else { "已复制" });
                            }
                            ui.label(
                                RichText::new(format!(
                                    "· {}。客户端点名的模型在列表里就直接用；claude-sonnet-4-5-20250929 这类带日期或短横的写法会自动对上；认不出来的回落到上面选的模型",
                                    format_checked_at(Some(cache.fetched_at))
                                ))
                                .size(12.0)
                                .color(palette.text_muted),
                            );
                        } else {
                            ui.label(
                                RichText::new("模型列表：还没有从账号拉取过，暂用内置的常用模型。客户端点名的模型在列表里就直接用；claude-sonnet-4-5-20250929 这类带日期或短横的写法会自动对上；认不出来的回落到上面选的模型")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        }
                        });
                    });
                });

                let effort_hint = if let Some(effort) =
                    current_model_info.as_ref().and_then(|m| m.effort.as_ref())
                {
                    if !effort.options.is_empty() {
                        format!(
                            "推理档位：该模型可选 {}，悬停模型在右侧选择；只选模型即用上游默认（{}）。客户端自己点名档位时以客户端为准（Codex 的 /model、Claude Code 的 thinking 预算），模型不支持该档位时就近取值",
                            effort.options.join(" / "),
                            effort.default.as_deref().unwrap_or("未标注")
                        )
                    } else {
                        "推理档位：该模型没有可调的推理档位。客户端自己点名档位时以客户端为准（Codex 的 /model、Claude Code 的 thinking 预算），模型不支持该档位时就近取值".to_string()
                    }
                } else {
                    "推理档位：该模型没有可调的推理档位。客户端自己点名档位时以客户端为准（Codex 的 /model、Claude Code 的 thinking 预算），模型不支持该档位时就近取值".to_string()
                };
                form_hint(ui, palette, &effort_hint, false);

                ui.add_space(14.0);

                // 4. 上游端点 (boxed-radio)
                let ep = self.config.endpoint.clone();
                form_field(ui, palette, "上游端点", |ui| {
                    if let Some(next) = ant_boxed_radio_group(
                        ui,
                        palette,
                        &[
                            ("auto", "自动"),
                            ("amazonq", "Amazon Q"),
                            ("codewhisperer", "CodeWhisperer"),
                        ],
                        &ep,
                    ) {
                        self.patch_config(json!({ "endpoint": next }), false);
                    }
                });
                form_hint(
                    ui,
                    palette,
                    "推荐自动 = 先 Amazon Q，失败再试 CodeWhisperer（与 Kiro IDE 一致）",
                    false,
                );

                ui.add_space(14.0);

                // 5. 自动重试
                let mut retry_on = self.config.retry_enabled;
                form_field(ui, palette, "自动重试", |ui| {
                    if ant_switch_sized(ui, palette, &mut retry_on, BtnSize::Small).changed() {
                        self.patch_config(json!({ "retryEnabled": retry_on }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        "失败自动重试",
                        &format!("开：失败后先在同一个{source_noun}上按间隔重试，仍失败就静默换下一个{source_noun}继续重试，直到都试过。关：失败直接报给客户端，不重发。额度耗尽、被封、凭证失效的{source_noun}不管开关都会直接跳过。"),
                    );
                });

                if self.config.retry_enabled {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(FORM_INDENT);
                        ui.label(
                            RichText::new(format!("每个{source_noun}重试"))
                                .size(13.0)
                                .color(palette.text_muted),
                        );
                        if ant_input_number(
                            ui,
                            palette,
                            &mut self.max_retries_buf,
                            0,
                            10,
                            110.0,
                            "",
                        ) {
                            let val = self
                                .max_retries_buf
                                .trim()
                                .parse::<u32>()
                                .unwrap_or(self.config.max_retries)
                                .min(10);
                            if val != self.config.max_retries {
                                self.patch_config(json!({ "maxRetries": val }), false);
                            } else {
                                self.max_retries_buf = val.to_string();
                            }
                        }
                        ui.label(RichText::new("次").size(13.0).color(palette.text_muted));
                        paint_vertical_divider(ui, palette.border);
                        ui.label(RichText::new("间隔").size(13.0).color(palette.text_muted));
                        if ant_input_number(
                            ui,
                            palette,
                            &mut self.retry_delay_buf,
                            0,
                            10_000,
                            120.0,
                            "",
                        ) {
                            let val = self
                                .retry_delay_buf
                                .trim()
                                .parse::<u64>()
                                .unwrap_or(self.config.retry_delay_ms)
                                .min(10_000);
                            if val != self.config.retry_delay_ms {
                                self.patch_config(json!({ "retryDelayMs": val }), false);
                            } else {
                                self.retry_delay_buf = val.to_string();
                            }
                        }
                        ui.label(RichText::new("ms").size(13.0).color(palette.text_muted));
                    });
                }

                let retry_hint = if self.config.retry_enabled {
                    format!(
                        "失败后在同一个{source_noun}上重试 {} 次，仍失败就换下一个{source_noun}再重试 {} 次，直到都试过。已经开始输出就不会重发，避免出现两段拼接的回复",
                        self.config.max_retries, self.config.max_retries
                    )
                } else {
                    format!(
                        "失败直接报给客户端；额度耗尽、被封的{source_noun}仍会跳到下一个。已经开始输出就不会重发，避免出现两段拼接的回复"
                    )
                };
                form_hint(ui, palette, &retry_hint, false);

                ui.add_space(14.0);

                // 6. 连接保持
                form_field(ui, palette, "连接保持", |ui| {
                    ui.label(RichText::new("上游连接空闲").size(13.0).color(palette.text_muted));
                    if ant_input_number(
                        ui,
                        palette,
                        &mut self.keep_alive_buf,
                        KEEP_ALIVE_MIN_SEC,
                        KEEP_ALIVE_MAX_SEC,
                        120.0,
                        "60",
                    ) {
                        let val = self
                            .keep_alive_buf
                            .trim()
                            .parse::<u64>()
                            .unwrap_or(60)
                            .clamp(KEEP_ALIVE_MIN_SEC, KEEP_ALIVE_MAX_SEC);
                        if val != self.config.upstream_keep_alive_sec {
                            self.patch_config(json!({ "upstreamKeepAliveSec": val }), false);
                        } else {
                            self.keep_alive_buf = val.to_string();
                        }
                    }
                    ui.label(RichText::new("秒后断开").size(13.0).color(palette.text_muted));
                });
                form_hint(
                    ui,
                    palette,
                    "两次请求间隔在这个时间内会复用已有连接，省掉重新握手（实测约 0.6 秒）。网络库默认只保持 4 秒，agent 两轮之间通常更久；服务端要求更短时以服务端为准。留空按默认 60 秒",
                    false,
                );

                ui.add_space(14.0);

                // 7. 心跳保活
                let mut hb_on = self.config.heartbeat_enabled;
                form_field(ui, palette, "心跳保活", |ui| {
                    if ant_switch_sized(ui, palette, &mut hb_on, BtnSize::Small).changed() {
                        self.patch_config(json!({ "heartbeatEnabled": hb_on }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        "流式心跳",
                        "流式回复开始后，如果长时间没有新内容（写大文件、模型在思考、托管搜索），就补一条不带内容的保活消息，避免客户端当成断线。Anthropic 协议用官方 ping 事件，其余协议用 SSE 注释，客户端都会忽略。",
                    );
                });
                if self.config.heartbeat_enabled {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(FORM_INDENT);
                        ui.label(RichText::new("静默超过").size(13.0).color(palette.text_muted));
                        if ant_input_number(
                            ui,
                            palette,
                            &mut self.heartbeat_buf,
                            HEARTBEAT_MIN_SEC,
                            HEARTBEAT_MAX_SEC,
                            120.0,
                            "15",
                        ) {
                            let val = self
                                .heartbeat_buf
                                .trim()
                                .parse::<u64>()
                                .unwrap_or(15)
                                .clamp(HEARTBEAT_MIN_SEC, HEARTBEAT_MAX_SEC);
                            if val != self.config.heartbeat_interval_sec {
                                self.patch_config(json!({ "heartbeatIntervalSec": val }), false);
                            } else {
                                self.heartbeat_buf = val.to_string();
                            }
                        }
                        ui.label(RichText::new("秒发一次").size(13.0).color(palette.text_muted));
                    });
                }
                let hb_hint = if self.config.heartbeat_enabled {
                    format!(
                        "回复开始后静默超过 {} 秒就发一次保活，留空按默认 15 秒。回复开始前不发：那时发了就只能回 200，限流、鉴权失败的真实状态码就传不出去了",
                        self.config.heartbeat_interval_sec
                    )
                } else {
                    "关闭后长时间无输出时不发保活，带空闲超时的客户端可能会断开重连。回复开始前不发：那时发了就只能回 200，限流、鉴权失败的真实状态码就传不出去了".to_string()
                };
                form_hint(ui, palette, &hb_hint, false);

                ui.add_space(14.0);

                // 8. 工具
                form_field(ui, palette, "工具", |ui| {
                    let mut managed_tools = self.config.managed_tool_execution;
                    ui.add_enabled_ui(!self.config.disable_tools, |ui| {
                        if ant_switch_sized(ui, palette, &mut managed_tools, BtnSize::Small)
                            .changed()
                        {
                            self.patch_config(
                                json!({ "managedToolExecution": managed_tools }),
                                false,
                            );
                        }
                    });
                    dashed_help_label(
                        ui,
                        palette,
                        "工具执行模式",
                        "开启时：给模型挂上联网搜索，模型要搜时由反代调用 Kiro 自带的搜索并把结果交回（Codex 等客户端联网靠它）\n关闭时：反代不注入也不代执行任何工具，全部交给客户端",
                    );
                    ui.add_space(12.0);
                    let mut disable_tools = self.config.disable_tools;
                    if ant_switch_sized(ui, palette, &mut disable_tools, BtnSize::Small).changed()
                    {
                        self.patch_config(json!({ "disableTools": disable_tools }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        "禁用工具调用",
                        "开启时：去掉请求里的全部工具，历史里的工具调用也改写成文字，模型只能纯文本作答，适合纯聊天\n关闭时：客户端声明的工具原样交给模型",
                    );
                });
                if self.config.disable_tools {
                    form_hint(
                        ui,
                        palette,
                        "已禁用工具：Claude Code、Codex 这类 agent 将无法读写文件或执行命令",
                        true,
                    );
                }

                ui.add_space(14.0);

                // 9. 日志
                form_field(ui, palette, "日志", |ui| {
                    let mut log_req = self.config.log_requests;
                    if ant_switch_sized(ui, palette, &mut log_req, BtnSize::Small).changed() {
                        self.patch_config(json!({ "logRequests": log_req }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        "记录日志",
                        "关掉后请求照常处理、统计照常累计，但不再进下面的请求日志，也不写逐条请求的应用日志（失败告警仍会写）",
                    );
                    ui.add_space(12.0);
                    let mut log_stream = self.config.log_stream_events;
                    if ant_switch_sized(ui, palette, &mut log_stream, BtnSize::Small).changed() {
                        self.patch_config(json!({ "logStreamEvents": log_stream }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        "流式日志",
                        "每个请求结束后往应用日志写一行流式摘要：文本块、推理块、工具调用、托管搜索各多少，首字耗时与请求体大小。排查问题时再开",
                    );
                });

                ui.add_space(14.0);

                // 10. 载荷 (KB)
                form_field(ui, palette, "载荷 (KB)", |ui| {
                    if ant_input_number(
                        ui,
                        palette,
                        &mut self.payload_limit_buf,
                        PAYLOAD_LIMIT_MIN_KB,
                        PAYLOAD_LIMIT_MAX_KB,
                        140.0,
                        "153600",
                    ) {
                        let val = self
                            .payload_limit_buf
                            .trim()
                            .parse::<u64>()
                            .unwrap_or(self.config.payload_limit_kb)
                            .clamp(PAYLOAD_LIMIT_MIN_KB, PAYLOAD_LIMIT_MAX_KB);
                        if val != self.config.payload_limit_kb {
                            self.patch_config(json!({ "payloadLimitKb": val }), false);
                        } else {
                            self.payload_limit_buf = val.to_string();
                        }
                    }
                });
                form_hint(
                    ui,
                    palette,
                    "发往 Kiro 的请求体上限，默认 153600（150MB）。超了先截断最旧的超长历史消息（通常是大段工具输出），还不够再丢最旧的历史；系统提示和最近 4 条始终保留。遇到上游因请求体过大报 400 时调小，900 是稳定值",
                    false,
                );

                ui.add_space(14.0);

                // 11. 其它
                form_field(ui, palette, &tr("proxy.otherOptions", "其它"), |ui| {
                    let mut session_sticky = self.config.session_sticky;
                    if ant_switch_sized(ui, palette, &mut session_sticky, BtnSize::Small).changed()
                    {
                        self.patch_config(json!({ "sessionSticky": session_sticky }), false);
                    }
                    dashed_help_label(
                        ui,
                        palette,
                        &tr("proxy.sessionSticky", "会话粘连"),
                        &tr(
                            "proxy.sessionStickyHint",
                            "开启时：同一会话尽量固定路由到同一个账号，提高提示词缓存命中率；账号不可用时自动重新分配",
                        ),
                    );
                    ui.add_space(12.0);
                    let mut auto_start = self.config.auto_start;
                    if ant_checkbox(ui, palette, &mut auto_start, &t("proxy.autoStart")).changed()
                    {
                        self.patch_config(json!({ "autoStart": auto_start }), false);
                    }
                    ui.add_space(8.0);
                    let mut require_key = self.config.require_api_key;
                    if ant_checkbox(
                        ui,
                        palette,
                        &mut require_key,
                        &tr("proxy.requireApiKey", "强制校验 API Key"),
                    )
                    .changed()
                    {
                        self.patch_config(json!({ "requireApiKey": require_key }), false);
                    }
                });
                if !self.config.require_api_key {
                    form_hint(
                        ui,
                        palette,
                        "关掉校验等于本机任何程序都能白用你的账号额度",
                        true,
                    );
                }
            },
        );
    }

    fn selected_group_labels(&self, is_key_source: bool) -> Vec<String> {
        if is_key_source {
            let kd = get_key_data_arc();
            let groups = kd.groups.as_deref().unwrap_or(&[]);
            self.config
                .key_group_ids
                .iter()
                .filter_map(|id| {
                    let g = groups.iter().find(|g| &g.id == id)?;
                    let cnt = kd
                        .keys
                        .iter()
                        .filter(|k| !is_key_trashed(k) && group_ids_of_key(k).contains(&g.id))
                        .count();
                    Some(format!("{} ({cnt})", g.name))
                })
                .collect()
        } else {
            let ad = get_account_data_arc();
            let groups = ad.groups.as_deref().unwrap_or(&[]);
            self.config
                .group_ids
                .iter()
                .filter_map(|id| {
                    let g = groups.iter().find(|g| &g.id == id)?;
                    let cnt = ad
                        .accounts
                        .iter()
                        .filter(|a| !is_account_trashed(a) && group_ids_of_account(a).contains(&g.id))
                        .count();
                    Some(format!("{} ({cnt})", g.name))
                })
                .collect()
        }
    }

    fn selected_member_labels(
        &self,
        is_key_source: bool,
        mask_acc_email: bool,
        mask_acc_nick: bool,
        mask_key_val: bool,
        mask_key_email: bool,
        mask_key_note: bool,
    ) -> Vec<String> {
        if is_key_source {
            let kd = get_key_data_arc();
            self.config
                .key_ids
                .iter()
                .filter_map(|id| {
                    let k = kd.keys.iter().find(|k| &k.id == id)?;
                    let key_disp = display_key(&k.key, mask_key_val);
                    if let Some(em) = k.email.as_deref().filter(|s| !s.is_empty()) {
                        Some(format!("{} · {key_disp}", display_email(em, mask_key_email)))
                    } else {
                        let note = display_note(k.note.as_deref(), mask_key_note);
                        Some(if note.is_empty() {
                            key_disp
                        } else {
                            format!("{note} · {key_disp}")
                        })
                    }
                })
                .collect()
        } else {
            let ad = get_account_data_arc();
            self.config
                .account_ids
                .iter()
                .filter_map(|id| {
                    let a = ad.accounts.iter().find(|a| &a.id == id)?;
                    let mut lbl = display_email(&a.email, mask_acc_email);
                    if let Some(nick) = a.nickname.as_deref().filter(|s| !s.is_empty()) {
                        if !mask_acc_nick {
                            lbl = format!("{lbl} · {nick}");
                        }
                    }
                    Some(lbl)
                })
                .collect()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pool_dropdown(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        trig_r: Rect,
        is_key_source: bool,
        mode: &str,
        mask_acc_email: bool,
        mask_acc_nick: bool,
        mask_key_val: bool,
        mask_key_email: bool,
        mask_key_note: bool,
    ) {
        let popup_w = trig_r.width().max(260.0);
        let popup_pos = pos2(trig_r.min.x, trig_r.max.y + 4.0);
        let area_resp = egui::Area::new(egui::Id::NULL.with("proxy_pool_dropdown"))
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .shadow(hover_shadow(palette))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(popup_w - 16.0);
                        ant_text_input(
                            ui,
                            palette,
                            &mut self.member_search,
                            popup_w - 16.0,
                            "搜索…",
                        );
                        ui.add_space(6.0);
                        let needle = self.member_search.trim().to_lowercase();
                        egui::ScrollArea::vertical()
                            .id_salt(egui::Id::NULL.with("proxy_pool_popup_scroll"))
                            .max_height(220.0)
                            .show(ui, |ui| {
                                if mode == "group" {
                                    if is_key_source {
                                        let kd = get_key_data_arc();
                                        let groups = kd.groups.as_deref().unwrap_or(&[]);
                                        let mut any = false;
                                        for g in groups {
                                            let cnt = kd
                                                .keys
                                                .iter()
                                                .filter(|k| {
                                                    !is_key_trashed(k)
                                                        && group_ids_of_key(k).contains(&g.id)
                                                })
                                                .count();
                                            let lbl = format!("{} ({cnt})", g.name);
                                            if !needle.is_empty()
                                                && !lbl.to_lowercase().contains(&needle)
                                            {
                                                continue;
                                            }
                                            any = true;
                                            let selected = self.config.key_group_ids.contains(&g.id);
                                            if select_option_row(ui, palette, &lbl, selected, true)
                                                .clicked()
                                            {
                                                let mut next = self.config.key_group_ids.clone();
                                                if selected {
                                                    next.retain(|id| id != &g.id);
                                                } else {
                                                    next.push(g.id.clone());
                                                }
                                                self.change_pool(json!({ "keyGroupIds": next }));
                                            }
                                        }
                                        if !any {
                                            ui.label(
                                                RichText::new("还没有 API Key 分组")
                                                    .size(12.0)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    } else {
                                        let ad = get_account_data_arc();
                                        let groups = ad.groups.as_deref().unwrap_or(&[]);
                                        let mut any = false;
                                        for g in groups {
                                            let cnt = ad
                                                .accounts
                                                .iter()
                                                .filter(|a| {
                                                    !is_account_trashed(a)
                                                        && group_ids_of_account(a).contains(&g.id)
                                                })
                                                .count();
                                            let lbl = format!("{} ({cnt})", g.name);
                                            if !needle.is_empty()
                                                && !lbl.to_lowercase().contains(&needle)
                                            {
                                                continue;
                                            }
                                            any = true;
                                            let selected = self.config.group_ids.contains(&g.id);
                                            if select_option_row(ui, palette, &lbl, selected, true)
                                                .clicked()
                                            {
                                                let mut next = self.config.group_ids.clone();
                                                if selected {
                                                    next.retain(|id| id != &g.id);
                                                } else {
                                                    next.push(g.id.clone());
                                                }
                                                self.change_pool(json!({ "groupIds": next }));
                                            }
                                        }
                                        if !any {
                                            ui.label(
                                                RichText::new("还没有账号分组")
                                                    .size(12.0)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    }
                                } else if is_key_source {
                                    let kd = get_key_data_arc();
                                    let mut any = false;
                                    for k in kd.keys.iter().filter(|k| !is_key_trashed(k)) {
                                        let key_disp = display_key(&k.key, mask_key_val);
                                        let lbl = if let Some(em) =
                                            k.email.as_deref().filter(|s| !s.is_empty())
                                        {
                                            format!(
                                                "{} · {key_disp}",
                                                display_email(em, mask_key_email)
                                            )
                                        } else {
                                            let note = display_note(k.note.as_deref(), mask_key_note);
                                            if note.is_empty() {
                                                key_disp
                                            } else {
                                                format!("{note} · {key_disp}")
                                            }
                                        };
                                        if !needle.is_empty()
                                            && !lbl.to_lowercase().contains(&needle)
                                        {
                                            continue;
                                        }
                                        any = true;
                                        let selected = self.config.key_ids.contains(&k.id);
                                        if select_option_row(ui, palette, &lbl, selected, true)
                                            .clicked()
                                        {
                                            let mut next = self.config.key_ids.clone();
                                            if selected {
                                                next.retain(|id| id != &k.id);
                                            } else {
                                                next.push(k.id.clone());
                                            }
                                            self.change_pool(json!({ "keyIds": next }));
                                        }
                                    }
                                    if !any {
                                        ui.label(
                                            RichText::new("没有匹配的 API Key")
                                                .size(12.0)
                                                .color(palette.text_muted),
                                        );
                                    }
                                } else {
                                    let ad = get_account_data_arc();
                                    let mut any = false;
                                    for a in ad.accounts.iter().filter(|a| !is_account_trashed(a)) {
                                        let mut lbl = display_email(&a.email, mask_acc_email);
                                        if let Some(nick) =
                                            a.nickname.as_deref().filter(|s| !s.is_empty())
                                        {
                                            if !mask_acc_nick {
                                                lbl = format!("{lbl} · {nick}");
                                            }
                                        }
                                        if a.status == "banned" {
                                            lbl.push_str(" [已封禁]");
                                        }
                                        if !needle.is_empty()
                                            && !lbl.to_lowercase().contains(&needle)
                                        {
                                            continue;
                                        }
                                        any = true;
                                        let selected = self.config.account_ids.contains(&a.id);
                                        let enabled = a.status != "banned";
                                        if select_option_row(ui, palette, &lbl, selected, enabled)
                                            .clicked()
                                            && enabled
                                        {
                                            let mut next = self.config.account_ids.clone();
                                            if selected {
                                                next.retain(|id| id != &a.id);
                                            } else {
                                                next.push(a.id.clone());
                                            }
                                            self.change_pool(json!({ "accountIds": next }));
                                        }
                                    }
                                    if !any {
                                        ui.label(
                                            RichText::new("没有匹配的账号")
                                                .size(12.0)
                                                .color(palette.text_muted),
                                        );
                                    }
                                }
                            });
                    });
            });

        let popup_r = area_resp.response.rect;
        let (clicked_outside, esc) = ctx.input(|i| {
            let esc = i.key_pressed(egui::Key::Escape);
            let click_out = i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !popup_r.contains(p) && !trig_r.contains(p));
            (click_out, esc)
        });
        if clicked_outside || esc {
            self.pool_dropdown_open = false;
        }
    }

    fn render_model_cascader_popup(
        &mut self,
        ctx: &egui::Context,
        palette: &ThemePalette,
        trig_r: Rect,
        models: &[KiroModelInfo],
    ) {
        let hovered_id = self
            .cascader_hover_model
            .clone()
            .unwrap_or_else(|| self.config.default_model.clone());
        let hovered_effort = models
            .iter()
            .find(|m| m.model_id == hovered_id)
            .and_then(|m| m.effort.as_ref())
            .filter(|e| !e.options.is_empty());

        let left_w = trig_r.width().max(320.0);
        let right_w = if hovered_effort.is_some() { 156.0 } else { 0.0 };
        let total_popup_w = left_w + if right_w > 0.0 { right_w + 17.0 } else { 0.0 };
        let content_rect = ctx.content_rect();
        let mut popup_x = trig_r.min.x;
        if popup_x + total_popup_w > content_rect.max.x - 12.0 {
            popup_x = (content_rect.max.x - 12.0 - total_popup_w).max(12.0);
        } else if popup_x < 12.0 {
            popup_x = 12.0;
        }
        let est_popup_h = 300.0;
        let popup_y = if trig_r.max.y + 4.0 + est_popup_h > content_rect.max.y - 12.0
            && trig_r.min.y - 4.0 - est_popup_h >= content_rect.min.y + 12.0
        {
            trig_r.min.y - 4.0 - est_popup_h
        } else {
            (trig_r.max.y + 4.0).min((content_rect.max.y - est_popup_h - 12.0).max(12.0))
        };
        let popup_pos = pos2(popup_x, popup_y);

        let mut close_popup = false;
        let area_resp = egui::Area::new(egui::Id::NULL.with("proxy_model_cascader_popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(popup_pos)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .shadow(hover_shadow(palette))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            // 左列：模型列表 + 搜索
                            ui.allocate_ui_with_layout(
                                Vec2::new(left_w - 16.0, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(left_w - 16.0);
                                    ant_text_input(
                                        ui,
                                        palette,
                                        &mut self.model_search,
                                        left_w - 16.0,
                                        "搜索模型…",
                                    );
                                    ui.add_space(6.0);
                                    let q = self.model_search.trim().to_lowercase();
                                    egui::ScrollArea::vertical()
                                        .id_salt(egui::Id::NULL.with("proxy_model_cascader_left"))
                                        .max_height(240.0)
                                        .auto_shrink([false, true])
                                        .show(ui, |ui| {
                                            for m in models {
                                                let label = Self::model_label(m);
                                                if !q.is_empty()
                                                    && !label.to_lowercase().contains(&q)
                                                    && !m.model_id.to_lowercase().contains(&q)
                                                {
                                                    continue;
                                                }
                                                let has_effort = m
                                                    .effort
                                                    .as_ref()
                                                    .is_some_and(|e| !e.options.is_empty());
                                                let is_selected =
                                                    m.model_id == self.config.default_model;
                                                let is_focused = m.model_id == hovered_id;
                                                let resp = cascader_model_row(
                                                    ui,
                                                    palette,
                                                    &label,
                                                    is_selected || is_focused,
                                                    has_effort,
                                                );
                                                if resp.hovered() {
                                                    self.cascader_hover_model =
                                                        Some(m.model_id.clone());
                                                }
                                                if resp.clicked() {
                                                    let next_effort = m
                                                        .effort
                                                        .as_ref()
                                                        .and_then(|e| e.default.clone())
                                                        .unwrap_or_default();
                                                    self.patch_config(
                                                        json!({
                                                            "defaultModel": m.model_id,
                                                            "defaultEffort": next_effort,
                                                        }),
                                                        true,
                                                    );
                                                    close_popup = true;
                                                }
                                            }
                                        });
                                },
                            );

                            // 右列：推理档位
                            if let Some(eff) = hovered_effort {
                                paint_vertical_divider(ui, palette.border_secondary);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(right_w, 0.0),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        ui.set_width(right_w);
                                        ui.label(
                                            RichText::new("推理档位")
                                                .size(11.5)
                                                .color(palette.text_muted),
                                        );
                                        ui.add_space(4.0);
                                        let is_cur_model = hovered_id == self.config.default_model;
                                        egui::ScrollArea::vertical()
                                            .id_salt(
                                                egui::Id::NULL.with("proxy_model_cascader_right"),
                                            )
                                            .max_height(240.0)
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                let default_active = is_cur_model
                                                    && self.config.default_effort.is_empty();
                                                if select_option_row(
                                                    ui,
                                                    palette,
                                                    "上游默认（不传）",
                                                    default_active,
                                                    true,
                                                )
                                                .clicked()
                                                {
                                                    self.patch_config(
                                                        json!({
                                                            "defaultModel": hovered_id,
                                                            "defaultEffort": "",
                                                        }),
                                                        true,
                                                    );
                                                    close_popup = true;
                                                }
                                                for opt in &eff.options {
                                                    let lbl = if eff.default.as_deref()
                                                        == Some(opt.as_str())
                                                    {
                                                        format!("{opt}（默认）")
                                                    } else {
                                                        opt.clone()
                                                    };
                                                    let active = is_cur_model
                                                        && self.config.default_effort == *opt;
                                                    if select_option_row(
                                                        ui, palette, &lbl, active, true,
                                                    )
                                                    .clicked()
                                                    {
                                                        self.patch_config(
                                                            json!({
                                                                "defaultModel": hovered_id,
                                                                "defaultEffort": opt,
                                                            }),
                                                            true,
                                                        );
                                                        close_popup = true;
                                                    }
                                                }
                                            });
                                    },
                                );
                            }
                        });
                    });
            });

        let popup_r = area_resp.response.rect;
        let (clicked_outside, esc) = ctx.input(|i| {
            let esc = i.key_pressed(egui::Key::Escape);
            let click_out = i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !popup_r.contains(p) && !trig_r.contains(p));
            (click_out, esc)
        });
        if close_popup || clicked_outside || esc {
            self.model_dropdown_open = false;
        }
    }

    // ============ 4. 12 客户端接入 (<a-card title="一键接入桌面 agent">) ============

    fn render_clients_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let clients_loading = self.clients_loading;
        let mut trigger_recheck = false;

        let groups: [(&str, &str, &[&str]); 2] = [
            ("命令行 Agent", "终端运行", &["claudeCode", "codex", "deepseek"]),
            (
                "桌面应用",
                "可视化图形界面客户端",
                &[
                    "claudeApp",
                    "codexApp",
                    "deepseekApp",
                    "kiroIde",
                    "cursor",
                    "vscode",
                    "workbuddy",
                    "qoder",
                    "zcode",
                    "kimi",
                ],
            ),
        ];

        let mut clicked_target: Option<String> = None;
        let openai_url = self.openai_base_url();

        ant_card_headered(
            ui,
            palette,
            "一键接入桌面 agent",
            "",
            |ui| {
                ui.add_enabled_ui(!clients_loading, |ui| {
                    let lbl = if clients_loading { "检测中…" } else { "重新检测" };
                    if ant_button(
                        ui,
                        palette,
                        lbl,
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                    )
                    .clicked()
                    {
                        trigger_recheck = true;
                    }
                });
            },
            |ui| {
                let avail_w = ui.available_width();
                let cols_n = ((avail_w + 10.0) / 310.0).floor().clamp(1.0, 6.0) as usize;

                for (g_idx, (g_title, g_hint, targets)) in groups.iter().enumerate() {
                    if g_idx > 0 {
                        ui.add_space(16.0);
                        paint_hairline_divider(ui, palette.border);
                        ui.add_space(16.0);
                    }
                    ui.horizontal(|ui| {
                        ui.label(strong(*g_title, 13.0).color(palette.text_primary));
                        ui.label(RichText::new(*g_hint).size(12.0).color(palette.text_muted));
                    });
                    ui.add_space(10.0);

                    let gap = 10.0;
                    let tile_w = ((avail_w - gap * (cols_n.saturating_sub(1) as f32)) / (cols_n as f32)).max(180.0);

                    for (r_idx, row_chunk) in targets.chunks(cols_n).enumerate() {
                        if r_idx > 0 {
                            ui.add_space(gap);
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &target in row_chunk {
                                let meta = client_meta(target);
                                let state = self.clients.iter().find(|c| c.target == target);
                                let installed = state.is_some_and(|s| s.installed);
                                let applied = state.is_some_and(|s| s.applied);
                                let conn = self.client_connections.get(target);
                                if render_client_tile(
                                    ui, palette, meta, installed, applied, conn, tile_w,
                                )
                                .clicked()
                                {
                                    clicked_target = Some(target.to_string());
                                }
                            }
                        });
                    }
                }

                ui.add_space(12.0);
                let mut hint_job = egui::text::LayoutJob::default();
                let muted_fmt = egui::TextFormat {
                    font_id: FontId::proportional(12.0),
                    color: palette.text_muted,
                    ..Default::default()
                };
                hint_job.append(
                    "点卡片查看配置文件位置与写入 / 还原操作。其它 OpenAI 兼容客户端（Cherry Studio、Cline、Continue 等）手动填上面的 ",
                    0.0,
                    muted_fmt.clone(),
                );
                hint_job.append(
                    &openai_url,
                    0.0,
                    egui::TextFormat {
                        font_id: FontId::monospace(12.0),
                        color: palette.text_muted,
                        ..Default::default()
                    },
                );
                hint_job.append(" 与 API Key 即可。", 0.0, muted_fmt);
                ui.add(egui::Label::new(hint_job).wrap());

                if self.progress_target.as_deref() == Some("cursor")
                    && !self.progress_lines.is_empty()
                {
                    ui.add_space(12.0);
                    let mut clear_cursor_log = false;
                    ui.horizontal(|ui| {
                        ui.label(
                            strong(
                                tr("proxy.cursorInstallLog", "Cursor++ 安装输出日志"),
                                12.5,
                            )
                            .color(palette.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ant_button(
                                ui,
                                palette,
                                &tr("common.clear", "清空"),
                                BtnKind::Text,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                clear_cursor_log = true;
                            }
                            if ant_button(
                                ui,
                                palette,
                                &tr("common.copy", "复制"),
                                BtnKind::Text,
                                BtnSize::Small,
                                Some(Icon::Copy),
                            )
                            .clicked()
                            {
                                let _ = copy_to_clipboard(&self.progress_lines.join("\n"));
                                toast("success", tr("common.copied", "已复制"));
                            }
                        });
                    });
                    ui.add_space(4.0);
                    Frame::new()
                        .fill(palette.bg_code)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("proxy_cursor_live_progress_scroll")
                                .max_height(140.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for line in &self.progress_lines {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(palette.text_muted),
                                        );
                                    }
                                });
                        });
                    if clear_cursor_log {
                        self.progress_lines.clear();
                        self.progress_target = None;
                    }
                }
            },
        );

        if trigger_recheck {
            self.trigger_load_clients(true);
        }
        if let Some(t) = clicked_target {
            self.client_detail_target = Some(t);
        }
    }

    // ============ 5. 请求日志与统计 (<a-card class="log-card">) ============

    fn render_logs_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");

        let logs_count = self.logs.len();
        let mut do_refresh = false;
        let mut do_clear_logs = false;
        let mut do_reset_stats = false;

        let total_done = self.status.succeeded + self.status.failed;
        let rate = if total_done > 0 {
            (self.status.succeeded as f64 / total_done as f64) * 100.0
        } else {
            0.0
        };
        let rate_color = if self.status.requests == 0 {
            palette.text_primary
        } else if rate >= 95.0 {
            palette.success
        } else if rate >= 80.0 {
            palette.warning
        } else {
            palette.danger
        };
        let total_tokens = self.status.input_tokens + self.status.output_tokens;

        let needle = self.log_search.trim().to_lowercase();
        let filtered: Vec<ProxyLogEntry> = self
            .logs
            .iter()
            .filter(|e| match self.log_filter {
                LogStateFilter::All => true,
                LogStateFilter::Active => e.state == "pending" || e.state == "streaming",
                LogStateFilter::Success => e.state == "success",
                LogStateFilter::Error => e.state == "error",
            })
            .filter(|e| {
                if needle.is_empty() {
                    return true;
                }
                e.model.to_lowercase().contains(&needle)
                    || e.kiro_model.to_lowercase().contains(&needle)
                    || e.path.to_lowercase().contains(&needle)
                    || e.protocol.to_lowercase().contains(&needle)
                    || e.account_email
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || e.key_name
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || e.client
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || e.session_action
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || e.error
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .cloned()
            .collect();

        let subtitle = format!("（{logs_count} 条，实时更新）");

        ant_card_headered(
            ui,
            palette,
            "请求日志",
            &subtitle,
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ant_button(
                    ui,
                    palette,
                    "清零统计",
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Trash),
                )
                .clicked()
                {
                    do_reset_stats = true;
                }
                ui.add_enabled_ui(logs_count > 0, |ui| {
                    if ant_button(
                        ui,
                        palette,
                        "清空日志",
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Trash),
                    )
                    .clicked()
                    {
                        do_clear_logs = true;
                    }
                });
                if ant_button(
                    ui,
                    palette,
                    "刷新",
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Refresh),
                )
                .clicked()
                {
                    do_refresh = true;
                }
            },
            |ui| {
                // 统计条（含缓存读写 token，估算值标注 ~）
                let cache_read_sum: u64 = self
                    .logs
                    .iter()
                    .filter_map(|e| e.cache_read_tokens)
                    .sum();
                let cache_write_sum: u64 = self
                    .logs
                    .iter()
                    .filter_map(|e| e.cache_write_tokens)
                    .sum();
                let cache_any_est = self.logs.iter().any(|e| e.cache_estimated == Some(true));
                let est_prefix = if cache_any_est { "~" } else { "" };

                let avail_w = ui.available_width();
                let cols_n = if avail_w < 820.0 { 4 } else { 8 };
                let gap = 10.0;
                let cell_w = ((avail_w - gap * ((cols_n - 1) as f32)) / (cols_n as f32)).max(84.0);
                let cache_read_val = format!("{est_prefix}{}", format_tokens(cache_read_sum));
                let cache_write_val = format!("{est_prefix}{}", format_tokens(cache_write_sum));
                let cache_read_lbl = if cache_any_est {
                    tr("proxy.statCacheReadEst", "缓存读 (估算)")
                } else {
                    tr("relay.colCacheRead", "缓存读取")
                };
                let cache_write_lbl = if cache_any_est {
                    tr("proxy.statCacheWriteEst", "缓存写 (估算)")
                } else {
                    tr("relay.colCacheWrite", "缓存写入")
                };
                let cells: Vec<(String, Option<&'static str>, String, Color32)> = vec![
                    (
                        self.status.requests.to_string(),
                        None,
                        tr("proxy.statRequests", "请求"),
                        palette.text_primary,
                    ),
                    (
                        self.status.succeeded.to_string(),
                        None,
                        tr("proxy.statSucceeded", "成功"),
                        palette.success,
                    ),
                    (
                        self.status.failed.to_string(),
                        None,
                        tr("proxy.statFailed", "失败"),
                        palette.danger,
                    ),
                    (
                        format!("{rate:.1}"),
                        Some("%"),
                        tr("proxy.statRate", "成功率"),
                        rate_color,
                    ),
                    (
                        format_tokens(total_tokens),
                        None,
                        tr("proxy.statTokens", "消耗 Tokens"),
                        palette.text_primary,
                    ),
                    (cache_read_val, None, cache_read_lbl, palette.primary),
                    (cache_write_val, None, cache_write_lbl, palette.text_muted),
                    (
                        format_credits(Some(self.status.credits), true),
                        None,
                        tr("proxy.statCredits", "消耗积分"),
                        palette.text_primary,
                    ),
                ];

                for (r_idx, chunk) in cells.chunks(cols_n).enumerate() {
                    if r_idx > 0 {
                        ui.add_space(gap);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (val, suffix, label, num_col) in chunk {
                            render_stat_cell(ui, palette, cell_w, val, *suffix, label, *num_col);
                        }
                    });
                }

                ui.add_space(12.0);

                // 搜索 & 状态筛选
                ui.horizontal_wrapped(|ui| {
                    let prev_search = self.log_search.clone();
                    ant_text_input(
                        ui,
                        palette,
                        &mut self.log_search,
                        260.0,
                        "搜索模型 / 路径 / 账号 / Key / 错误…",
                    );
                    if self.log_search != prev_search {
                        self.log_page = 0;
                    }
                    ui.add_space(4.0);
                    for (flt, lbl) in [
                        (LogStateFilter::All, "全部"),
                        (LogStateFilter::Active, "进行中"),
                        (LogStateFilter::Success, "成功"),
                        (LogStateFilter::Error, "失败"),
                    ] {
                        if chip_toggle(ui, palette, lbl, self.log_filter == flt).clicked() {
                            self.log_filter = flt;
                            self.log_page = 0;
                        }
                    }
                });

                ui.add_space(10.0);

                // 表头 (.ant-table-thead)
                let table_w = ui.available_width();
                let col_widths = compute_log_col_widths(table_w);
                render_log_table_header(ui, palette, &col_widths);

                if filtered.is_empty() {
                    ui.add_space(18.0);
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new(if self.logs.is_empty() {
                                "还没有请求。启动反代并在客户端里发一条消息就能看到这里的记录。"
                            } else {
                                "没有符合筛选条件的日志记录"
                            })
                            .size(13.0)
                            .color(palette.text_muted),
                        );
                    });
                    ui.add_space(18.0);
                    return;
                }

                let total_pages = (filtered.len() + LOG_PAGE_SIZE - 1) / LOG_PAGE_SIZE;
                if self.log_page >= total_pages {
                    self.log_page = total_pages.saturating_sub(1);
                }
                let start = self.log_page * LOG_PAGE_SIZE;
                let end = (start + LOG_PAGE_SIZE).min(filtered.len());

                egui::ScrollArea::vertical()
                    .id_salt(egui::Id::NULL.with("proxy_logs_scroll"))
                    .max_height(420.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for entry in &filtered[start..end] {
                            let acc_text = entry
                                .account_email
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .map(|e| display_email(e, mask_acc_email))
                                .unwrap_or_else(|| "-".to_string());
                            if render_log_table_row(
                                ui,
                                palette,
                                entry,
                                &acc_text,
                                &col_widths,
                                self.selected_log_id == Some(entry.id),
                            )
                            .clicked()
                            {
                                self.selected_log_id = Some(entry.id);
                            }
                        }
                    });

                if total_pages > 1 {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_enabled_ui(self.log_page + 1 < total_pages, |ui| {
                                if ant_button(
                                    ui,
                                    palette,
                                    "下一页",
                                    BtnKind::Default,
                                    BtnSize::Small,
                                    None,
                                )
                                .clicked()
                                {
                                    self.log_page += 1;
                                }
                            });
                            ui.label(
                                RichText::new(format!("{} / {} 页", self.log_page + 1, total_pages))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                            ui.add_enabled_ui(self.log_page > 0, |ui| {
                                if ant_button(
                                    ui,
                                    palette,
                                    "上一页",
                                    BtnKind::Default,
                                    BtnSize::Small,
                                    None,
                                )
                                .clicked()
                                {
                                    self.log_page -= 1;
                                }
                            });
                        });
                    });
                }
            },
        );

        if do_refresh {
            self.reload_sync_state();
        }
        if do_clear_logs {
            clear_proxy_logs();
            self.logs.clear();
            self.log_page = 0;
            self.selected_log_id = None;
        }
        if do_reset_stats {
            self.status = reset_proxy_stats();
            clear_proxy_usage();
            self.usage.clear();
            toast("success", "统计已清零");
        }
    }

    // ============ 6. 按账号消耗 (<a-card title="按账号消耗">) ============

    fn render_usage_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");

        ant_card_headered(
            ui,
            palette,
            "按账号消耗",
            "",
            |_| {},
            |ui| {
                for (idx, item) in self.usage.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(6.0);
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(display_email(&item.email, mask_acc_email))
                                .size(12.5)
                                .color(palette.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 12.0;
                            ui.label(
                                strong(
                                    format!("{} 积分", format_credits(Some(item.credits), true)),
                                    12.5,
                                )
                                .color(palette.primary),
                            );
                            if item.failed > 0 {
                                ui.label(
                                    RichText::new(format!("{} 次失败", item.failed))
                                        .size(12.5)
                                        .color(palette.tag(TagColor::Warning).2),
                                );
                            }
                            ui.label(
                                RichText::new(format!("{} 次请求", item.requests))
                                    .size(12.5)
                                    .color(palette.text_muted),
                            );
                        });
                    });
                }
            },
        );
    }

    // ============ 7. Kiro CLI 环境变量管理 (保留功能，折叠置于底部) ============

    fn render_kiro_cli_env_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    strong("Kiro CLI 环境变量（KIRO_API_KEY）", 15.0).color(palette.text_primary),
                );
                if let Some(ref st) = self.kiro_cli_env {
                    if st.value.is_some() {
                        ant_tag(ui, palette, "已配置", TagColor::Success);
                    } else {
                        ant_tag(ui, palette, "未配置", TagColor::Default);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let toggle_lbl = if self.cli_env_open { "收起" } else { "展开" };
                    if inline_link(ui, palette, toggle_lbl, 12.0, true).clicked() {
                        self.cli_env_open = !self.cli_env_open;
                    }
                    if inline_link(ui, palette, "刷新", 12.0, !self.kiro_cli_busy).clicked() {
                        self.trigger_load_cli_env();
                    }
                });
            });

            if !self.cli_env_open {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("管理终端环境变量 KIRO_API_KEY（用于 kiro-cli 非交互模式，新开终端自动生效）")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                return;
            }

            ui.add_space(8.0);
            ui.label(
                RichText::new("Kiro CLI 读取环境变量 KIRO_API_KEY 登录，不用浏览器，适合 CI/CD 与自动化脚本。")
                    .size(12.0)
                    .color(palette.text_muted),
            );
            ui.add_space(8.0);

            if let Some(ref st) = self.kiro_cli_env {
                ui.horizontal_wrapped(|ui| {
                    ui.label(strong("当前状态：", 12.5).color(palette.text_primary));
                    if let Some(ref val) = st.value {
                        let shown = if self.kiro_cli_key_revealed {
                            val.clone()
                        } else {
                            mask_key(val)
                        };
                        ui.label(
                            RichText::new(shown)
                                .monospace()
                                .size(12.5)
                                .color(palette.success),
                        );
                        if inline_link(
                            ui,
                            palette,
                            if self.kiro_cli_key_revealed { "隐藏" } else { "显示" },
                            12.0,
                            true,
                        )
                        .clicked()
                        {
                            self.kiro_cli_key_revealed = !self.kiro_cli_key_revealed;
                        }
                        if inline_link(ui, palette, "复制", 12.0, true).clicked() {
                            let _ = copy_to_clipboard(val);
                            toast("success", "已复制 KIRO_API_KEY");
                        }
                    } else {
                        ui.label(RichText::new("尚未写入").size(12.5).color(palette.text_muted));
                    }
                });
                if !st.locations.is_empty() {
                    for loc in &st.locations {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(loc)
                                    .monospace()
                                    .size(11.5)
                                    .color(palette.text_muted),
                            );
                            if Path::new(loc).exists()
                                && inline_link(ui, palette, "定位", 12.0, true).clicked()
                            {
                                reveal_exported(Path::new(loc));
                            }
                        });
                    }
                }
            }

            ui.add_space(8.0);
            let gateway_keys = get_key_data_arc();
            let live_keys: Vec<_> = gateway_keys
                .keys
                .iter()
                .filter(|k| !is_key_trashed(k))
                .collect();

            ui.horizontal_wrapped(|ui| {
                ui.label(strong("写入 Key：", 12.5).color(palette.text_primary));
                ant_text_input(
                    ui,
                    palette,
                    &mut self.kiro_cli_key_input,
                    280.0,
                    "输入或从网关选择 ksk_...",
                );
                if !live_keys.is_empty() {
                    egui::ComboBox::from_id_salt(egui::Id::NULL.with("kiro_cli_env_pick_key"))
                        .selected_text("从网关 Key 选用")
                        .width(170.0)
                        .show_ui(ui, |ui| {
                            for k in &live_keys {
                                let label = k
                                    .email
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                    .or(k.note.as_deref().filter(|s| !s.is_empty()))
                                    .map(|n| format!("{n} · {}", mask_key(&k.key)))
                                    .unwrap_or_else(|| mask_key(&k.key));
                                if ui
                                    .selectable_label(self.kiro_cli_key_input == k.key, label)
                                    .clicked()
                                {
                                    self.kiro_cli_key_input = k.key.clone();
                                }
                            }
                        });
                }
                let can_write =
                    !self.kiro_cli_busy && !self.kiro_cli_key_input.trim().is_empty();
                ui.add_enabled_ui(can_write, |ui| {
                    if ant_button(
                        ui,
                        palette,
                        "一键写入",
                        BtnKind::Primary,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        self.kiro_cli_busy = true;
                        let raw = self.kiro_cli_key_input.clone();
                        let inbox = self.inbox.clone();
                        spawn(async move {
                            let res = write_kiro_cli_env(&raw).await;
                            let mut g = inbox.lock().unwrap();
                            g.cli_env_status = Some(res);
                            g.cli_env_action_msg = Some("已写入，新开一个终端即可直接使用 kiro-cli");
                            repaint();
                        });
                    }
                });
                let can_remove = !self.kiro_cli_busy
                    && self.kiro_cli_env.as_ref().is_some_and(|s| s.managed);
                ui.add_enabled_ui(can_remove, |ui| {
                    if ant_button(
                        ui,
                        palette,
                        "移除",
                        BtnKind::Default,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        self.kiro_cli_busy = true;
                        let inbox = self.inbox.clone();
                        spawn(async move {
                            let res = remove_kiro_cli_env().await;
                            let mut g = inbox.lock().unwrap();
                            g.cli_env_status = Some(res);
                            g.cli_env_action_msg = Some("已移除 KIRO_API_KEY");
                            repaint();
                        });
                    }
                });
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("手动命令：").size(12.0).color(palette.text_muted));
                for sh in [
                    CliEnvShell::Zsh,
                    CliEnvShell::Bash,
                    CliEnvShell::PowerShell,
                    CliEnvShell::Cmd,
                ] {
                    if chip_toggle(ui, palette, sh.label(), self.kiro_cli_shell == sh).clicked() {
                        self.kiro_cli_shell = sh;
                    }
                }
                if inline_link(ui, palette, "复制命令", 12.0, true).clicked() {
                    let key_for_cmd = if !self.kiro_cli_key_input.trim().is_empty() {
                        self.kiro_cli_key_input.trim().to_string()
                    } else if let Some(v) = self.kiro_cli_env.as_ref().and_then(|s| s.value.clone())
                    {
                        v
                    } else {
                        "YOUR_KIRO_API_KEY".to_string()
                    };
                    let _ = copy_to_clipboard(&self.kiro_cli_shell.command(&key_for_cmd));
                    toast("success", "命令已复制");
                }
            });
            ui.add_space(4.0);
            let preview_key = if !self.kiro_cli_key_input.trim().is_empty() {
                if self.kiro_cli_key_revealed {
                    self.kiro_cli_key_input.trim().to_string()
                } else {
                    mask_key(self.kiro_cli_key_input.trim())
                }
            } else {
                self.kiro_cli_env
                    .as_ref()
                    .and_then(|s| s.value.as_deref())
                    .map(|v| {
                        if self.kiro_cli_key_revealed {
                            v.to_string()
                        } else {
                            mask_key(v)
                        }
                    })
                    .unwrap_or_else(|| "YOUR_KIRO_API_KEY".to_string())
            };
            Frame::new()
                .fill(palette.bg_code)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(self.kiro_cli_shell.command(&preview_key))
                            .monospace()
                            .size(11.5)
                            .color(palette.text_primary),
                    );
                });
            ui.add_space(4.0);
            ui.label(
                RichText::new(self.kiro_cli_shell.hint())
                    .size(11.5)
                    .color(palette.text_muted),
            );
        });
    }

    // ============ 8. 子弹窗 ============

    fn render_listen_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let mut open = self.listen_open;
        modal_window(ctx, "proxy_listen_modal", "本地反代 URL", 480.0, &mut open, |ui| {
            ui.label(strong("监听地址", 13.0).color(palette.text_primary));
            ui.add_space(6.0);
            for (allow_lan, addr, desc) in [
                (false, "127.0.0.1", "只有本机能连（推荐）"),
                (true, "0.0.0.0", "同一局域网的设备也能连"),
            ] {
                if ant_radio_line(
                    ui,
                    palette,
                    self.listen_allow_lan == allow_lan,
                    addr,
                    desc,
                )
                .clicked()
                {
                    self.listen_allow_lan = allow_lan;
                }
                ui.add_space(4.0);
            }

            ui.add_space(8.0);
            ui.label(strong("端口", 13.0).color(palette.text_primary));
            ui.add_space(4.0);
            ant_text_input(ui, palette, &mut self.listen_port_buf, 160.0, "1024 - 65535");

            let parsed_port = self.listen_port_buf.trim().parse::<u16>().ok();
            let port_changed = parsed_port.is_some_and(|p| p != self.config.port);

            if self.listen_allow_lan && !self.config.require_api_key {
                ui.add_space(10.0);
                ant_inline_alert(
                    ui,
                    palette,
                    TagColor::Error,
                    "局域网可访问但没开 API Key 校验，同网络的任何设备都能直接用你的额度",
                );
            } else if port_changed && self.clients.iter().any(|c| c.applied) {
                ui.add_space(10.0);
                ant_inline_alert(
                    ui,
                    palette,
                    TagColor::Warning,
                    "改端口后，已一键写入的客户端里还是旧地址，需要对它们重新写入",
                );
            }

            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ant_button(ui, palette, "保存", BtnKind::Primary, BtnSize::Middle, None)
                        .clicked()
                    {
                        let Some(raw) = parsed_port else {
                            toast("warn", "请填写合法的端口（1024 - 65535）");
                            return;
                        };
                        let port = raw.clamp(1024, 65535);
                        let allow_lan = self.listen_allow_lan;
                        self.listen_open = false;
                        if port != self.config.port || allow_lan != self.config.allow_lan {
                            self.patch_config(
                                json!({ "port": port, "allowLan": allow_lan }),
                                true,
                            );
                            toast(
                                "success",
                                if self.status.running {
                                    "已保存，服务已按新地址重启"
                                } else {
                                    "已保存"
                                },
                            );
                        }
                    }
                    if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.listen_open = false;
                    }
                });
            });
        });
        if !open {
            self.listen_open = false;
        }
    }

    fn render_start_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let mut open = self.start_confirm_open;
        modal_window(
            ctx,
            "proxy_start_confirm_modal",
            "反代有风险，使用需谨慎",
            480.0,
            &mut open,
            |ui| {
                for line in [
                    "• 属于非官方用法，异常流量可能触发风控，账号有被限流甚至封禁的可能。",
                    "• 调用消耗的是你自己账号的积分，agent 自动多轮调用时消耗很快。",
                    "• 客户端发出的内容（源码、密钥等）会原样转发给上游，请保持 API Key 校验开启。",
                ] {
                    ui.label(
                        RichText::new(line)
                            .size(13.0)
                            .color(palette.text_primary),
                    );
                    ui.add_space(4.0);
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            palette,
                            "我已知晓，确认启用",
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.start_confirm_open = false;
                            self.start_proxy_now();
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.start_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open {
            self.start_confirm_open = false;
        }
    }

    fn render_regen_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let mut open = self.regen_confirm_open;
        modal_window(
            ctx,
            "proxy_regen_key_confirm",
            "重新生成 API Key？",
            460.0,
            &mut open,
            |ui| {
                let applied_names: Vec<&str> = self
                    .clients
                    .iter()
                    .filter(|c| c.applied)
                    .map(|c| client_meta(&c.target).name)
                    .collect();
                let msg = if applied_names.is_empty() {
                    "旧 Key 会立即失效，用它连接的客户端需要换成新 Key。".to_string()
                } else {
                    format!(
                        "旧 Key 会立即失效。{} 里写的是旧 Key，生成后需要对它们重新「一键写入」。",
                        applied_names.join("、")
                    )
                };
                ui.label(RichText::new(msg).size(13.0).color(palette.text_primary));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_solid_danger_btn(ui, palette, "重新生成", true, None).clicked() {
                            self.regen_confirm_open = false;
                            self.do_regenerate_default_key();
                        }
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.regen_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open {
            self.regen_confirm_open = false;
        }
    }

    fn render_client_detail_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(target) = self.client_detail_target.clone() else {
            return;
        };
        let meta = client_meta(&target);
        let state = self.clients.iter().find(|c| c.target == target).cloned();
        let conn = self.client_connections.get(&target).cloned();
        let owned_by_relay = matches!(conn, Some(ProxyClientConnection::Relay { .. }));
        let mut open = true;
        let mut close_now = false;

        modal_window(ctx, "proxy_client_detail_modal", meta.name, 640.0, &mut open, |ui| {
            ui.horizontal(|ui| {
                paint_client_logo(ui, palette, meta.target, 22.0);
                match conn.as_ref() {
                    Some(ProxyClientConnection::Local) => {
                        ant_tag(ui, palette, &t("relay.badgeOnLocal"), TagColor::Success);
                    }
                    Some(ProxyClientConnection::Relay { .. }) => {
                        ant_tag(ui, palette, &t("relay.badgeOnRelayShort"), TagColor::Processing);
                    }
                    None => {}
                }
                if let Some(ref st) = state {
                    if !st.installed {
                        ant_tag(ui, palette, "未安装", TagColor::Default);
                    } else if st.applied && !owned_by_relay {
                        ant_tag(ui, palette, "已指向本反代", TagColor::Success);
                    } else if !owned_by_relay {
                        ant_tag(ui, palette, "未配置", TagColor::Default);
                    }
                }
                let short_site = meta
                    .site
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .trim_end_matches('/');
                if ant_button(
                    ui,
                    palette,
                    short_site,
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Globe),
                )
                .on_hover_text(meta.site)
                .clicked()
                {
                    let url = meta.site.to_string();
                    spawn(async move {
                        if let Err(e) = open_url(&url, None).await {
                            toast("error", format!("打开链接失败：{e}"));
                        }
                    });
                }
            });

            if owned_by_relay {
                ui.add_space(10.0);
                ant_inline_alert(
                    ui,
                    palette,
                    TagColor::Warning,
                    &tr(
                        "proxy.ownedByRelayWarn",
                        "该客户端当前归属于 API反代；如需切回本地反代，点击下方「一键写入」将覆盖原有指向。",
                    ),
                );
            }

            if let Some(ref st) = state {
                if let Some(ref warn) = st.warning {
                    ui.add_space(10.0);
                    let tag_col = if st.installed {
                        TagColor::Processing
                    } else {
                        TagColor::Warning
                    };
                    let (bg, border, _) = palette.tag(tag_col);
                    Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0, border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(warn).size(12.5).color(palette.text_primary));
                                if !st.installed
                                    && inline_link(ui, palette, "点击此处设置", 12.5, true)
                                        .clicked()
                                {
                                    self.pick_client_install_path(&target);
                                }
                            });
                        });
                }

                if let Some(ref install_path) = st.install_path {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(strong("安装位置", 12.5).color(palette.text_primary));
                        if st.custom_path == Some(true) {
                            ant_tag(ui, palette, "手动指定", TagColor::Processing);
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(install_path)
                                .monospace()
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                        let pick_lbl = if st.custom_path == Some(true) {
                            "重新选择"
                        } else {
                            "更改"
                        };
                        if inline_link(ui, palette, pick_lbl, 12.0, true).clicked() {
                            self.pick_client_install_path(&target);
                        }
                        if st.custom_path == Some(true)
                            && inline_link(ui, palette, "恢复自动检测", 12.0, true).clicked()
                        {
                            clear_custom_path(&target);
                            toast("success", "已恢复自动检测");
                            self.trigger_load_clients(true);
                        }
                    });
                }

                if let Some(ref cmd) = st.command {
                    ui.add_space(10.0);
                    ui.label(strong("启动命令", 12.5).color(palette.text_primary));
                    ui.add_space(4.0);
                    Frame::new()
                        .fill(palette.bg_code)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(cmd)
                                        .monospace()
                                        .size(12.5)
                                        .color(palette.text_primary),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ant_button(
                                        ui,
                                        palette,
                                        "",
                                        BtnKind::Text,
                                        BtnSize::Small,
                                        Some(Icon::Copy),
                                    )
                                    .on_hover_text("复制命令")
                                    .clicked()
                                    {
                                        let _ = copy_to_clipboard(cmd);
                                        toast("success", "命令已复制");
                                    }
                                });
                            });
                        });
                }

                if !st.paths.is_empty() {
                    ui.add_space(10.0);
                    ui.label(strong("配置文件", 12.5).color(palette.text_primary));
                    ui.add_space(4.0);
                    for p in &st.paths {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(p)
                                    .monospace()
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                            if inline_link(ui, palette, "定位文件", 12.0, true).clicked() {
                                Self::reveal_path_or_parent(p);
                            }
                            if inline_link(ui, palette, "复制路径", 12.0, true).clicked() {
                                let _ = copy_to_clipboard(p);
                                toast("success", "路径已复制");
                            }
                        });
                    }
                }

                ui.add_space(12.0);
                paint_hairline_divider(ui, palette.border);
                ui.add_space(12.0);

                ui.horizontal(|ui| {
                    if !st.installed {
                        let lbl = if self.clients_loading { "检测中…" } else { "重新检测" };
                        ui.add_enabled_ui(!self.clients_loading, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                lbl,
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Refresh),
                            )
                            .clicked()
                            {
                                self.trigger_load_clients(true);
                            }
                        });
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let open_verb = if meta.is_cli {
                            "打开终端运行"
                        } else if st.app_running == Some(true) {
                            "重启"
                        } else {
                            "打开"
                        };
                        ui.add_enabled_ui(st.installed && !self.launching_client, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                open_verb,
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::ExternalLink),
                            )
                            .clicked()
                            {
                                self.trigger_open_client(&target);
                            }
                        });

                        ui.add_enabled_ui(st.has_backup, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                "还原",
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                close_now = true;
                                self.client_prompt = Some(ClientPromptState {
                                    target: target.clone(),
                                    action: ClientActionKind::Restore,
                                    stage: PromptStage::Confirm,
                                    command: None,
                                    warning: None,
                                    error: None,
                                });
                            }
                        });

                        ui.add_enabled_ui(st.installed, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                "一键写入",
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Zap),
                            )
                            .on_disabled_hover_text(
                                st.warning.as_deref().unwrap_or("未检测到安装"),
                            )
                            .clicked()
                            {
                                if self.config.api_key.trim().is_empty() {
                                    toast("warn", "请先生成 API Key，客户端要靠它连上反代");
                                } else {
                                    close_now = true;
                                    self.client_prompt = Some(ClientPromptState {
                                        target: target.clone(),
                                        action: ClientActionKind::Apply,
                                        stage: PromptStage::Confirm,
                                        command: None,
                                        warning: None,
                                        error: None,
                                    });
                                }
                            }
                        });
                    });
                });
            }
        });

        if !open || close_now {
            self.client_detail_target = None;
        }
    }

    fn pick_client_install_path(&mut self, target: &str) {
        let spec = pick_dialog_options(target);
        let mut dlg = rfd::FileDialog::new().set_title(&spec.title);
        if let Some(ref def) = spec.default_path {
            if Path::new(def).exists() {
                dlg = dlg.set_directory(def);
            }
        }
        for (name, exts) in &spec.filters {
            let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
            dlg = dlg.add_filter(name, &refs);
        }
        let picked = if spec.directory {
            dlg.pick_folder()
        } else {
            dlg.pick_file()
        };
        let Some(path) = picked else {
            return;
        };
        let path_str = path.to_string_lossy().into_owned();
        let target_owned = target.to_string();
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = save_custom_path(&target_owned, &path_str).await;
            inbox.lock().unwrap().path_pick_done = Some((target_owned, res));
            repaint();
        });
    }

    fn reveal_path_or_parent(raw: &str) {
        let mut cur = Some(Path::new(raw));
        while let Some(p) = cur {
            if p.exists() {
                reveal_exported(p);
                return;
            }
            cur = p.parent();
        }
        toast("warn", "路径及其上级目录均不存在");
    }

    fn trigger_open_client(&mut self, target: &str) {
        self.launching_client = true;
        let target_owned = target.to_string();
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = open_proxy_client(&target_owned).await;
            inbox.lock().unwrap().open_client_done = Some((target_owned, res));
            repaint();
        });
    }

    fn client_confirm_lines(&self, target: &str, action: ClientActionKind) -> Vec<String> {
        let meta = client_meta(target);
        if action == ClientActionKind::Restore {
            let mut lines = vec![format!(
                "把 {} 的配置恢复成写入前的样子，本应用写入的内容将被撤销。",
                meta.name
            )];
            if target == "codexApp" {
                lines.push("桌面版如果开着，会先让它退出，还原完可以在最后一步启回来。".to_string());
            }
            if target == "cursor" {
                lines.push(
                    "移除 Cursor++ 里的 Kiro provider 并关闭 BYOK 模式，Cursor 回到官方后端。CCursor 补丁保留，下次写入无需重装；要彻底卸载可在终端运行 npx @cometix/ccursor uninstall。"
                        .to_string(),
                );
            }
            return lines;
        }

        let mut lines = vec![format!(
            "修改 {} 的本地配置文件，原文会完整备份，随时可以还原。",
            meta.name
        )];
        if matches!(
            self.client_connections.get(target),
            Some(ProxyClientConnection::Relay { .. })
        ) {
            lines.push(tr(
                "proxy.overwriteRelayWarn",
                "注意：该客户端当前已接入 API反代，继续写入将改为指向本地反代。",
            ));
        }
        let cursor_ready = self
            .clients
            .iter()
            .find(|c| c.target == "cursor")
            .and_then(|c| c.warning.as_ref())
            .is_none();

        match target {
            "codexApp" => {
                lines.push("桌面版只认全局默认 provider，所以会改 ~/.codex/config.toml 的 model / model_provider，不带 --profile 的 codex 命令也会跟着走反代。".to_string());
                lines.push("它运行时会自己回写这个文件，所以会先让它退出。".to_string());
            }
            "cursor" if !cursor_ready => {
                lines.push("首次写入会自动下载安装 CCursor（约 33MB，需要 Node.js 与网络），它会给 Cursor 的程序文件打补丁以支持自定义模型。「还原」只关闭 BYOK、不卸补丁，下次写入就不用再装。约需一两分钟。".to_string());
            }
            "claudeApp" => {
                lines.push("打开 Claude 桌面版的 3P 模式，推理端点从 api.anthropic.com 换成本地反代。".to_string());
            }
            "vscode" => {
                lines.push("在 chatLanguageModels.json 里加一组「Kiro Manager Lite」自定义端点，你已有的其它分组原样保留。".to_string());
                lines.push("API Key 一并写好，不用再去「管理语言模型」里手动填。".to_string());
            }
            "deepseekApp" => {
                lines.push("桌面版读的是它自己的 desktop profile，和命令行版不共享，需要单独写一次。".to_string());
                lines.push("同时把默认模型指到 Kiro，否则它仍走内置路由、发消息会报缺少 API Key。".to_string());
                lines.push("这份文件桌面版会热重载，通常不用重启。".to_string());
            }
            "qoder" => {
                lines.push("在 settings.json 里加入一组「Kiro Manager Lite」自定义提供方（带 API Key），插件开关和你自己加的提供方原样保留。".to_string());
                lines.push("Qoder 只在登录且账号允许自定义模型时才会显示它们。".to_string());
            }
            "kimi" => {
                lines.push("在 config.toml 里加入「kiro-manager-lite」供应商（带 API Key）和各模型的档位配置，Kimi 自己的供应商和默认模型原样保留。".to_string());
            }
            "zcode" => {
                lines.push("在 provider_config.json 里加入「Kiro Manager Lite」自定义供应商（带 API Key）和各模型的档位配置，你自己加的供应商原样保留。".to_string());
            }
            "workbuddy" => {
                lines.push("在 models.json 里加入 Kiro 模型（带 API Key），你在设置页加的自定义模型原样保留。".to_string());
            }
            _ => {}
        }
        lines
    }

    fn execute_client_prompt(&mut self, target: String, action: ClientActionKind) {
        self.progress_target = Some(target.clone());
        self.progress_lines.clear();
        self.client_prompt = Some(ClientPromptState {
            target: target.clone(),
            action,
            stage: PromptStage::Running,
            command: None,
            warning: None,
            error: None,
        });
        let info = Self::build_apply_info(&self.config);
        let inbox = self.inbox.clone();
        spawn(async move {
            let t_prog = target.clone();
            let progress = move |line: &str| {
                emit(AppEvent::ProxyClientProgress {
                    target: t_prog.clone(),
                    line: line.to_string(),
                });
            };
            let res = match action {
                ClientActionKind::Apply => apply_proxy_client(&target, &info, &progress).await,
                ClientActionKind::Restore => restore_proxy_client(&target, &info, &progress).await,
            };
            inbox.lock().unwrap().client_action_done = Some((target, action, res));
            repaint();
        });
    }

    fn render_client_prompt_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(prompt) = self.client_prompt.clone() else {
            return;
        };
        let meta = client_meta(&prompt.target);
        let verb = if prompt.action == ClientActionKind::Apply {
            "写入"
        } else {
            "还原"
        };
        let title = match prompt.stage {
            PromptStage::Confirm => format!("{verb} {} 配置", meta.name),
            PromptStage::Running => format!("正在{verb} {} 配置", meta.name),
            PromptStage::Done => format!("{} 配置{verb}完成", meta.name),
            PromptStage::Failed => format!("{} 配置{verb}失败", meta.name),
        };

        let mut open = true;
        let mut close_now = false;
        let mut trigger_run: Option<(String, ClientActionKind)> = None;

        modal_window(ctx, "proxy_client_prompt_modal", &title, 760.0, &mut open, |ui| {
            // Ant Steps (3步横向步骤条)
            let step_idx = match prompt.stage {
                PromptStage::Confirm => 0,
                PromptStage::Running => 1,
                PromptStage::Done | PromptStage::Failed => 2,
            };
            render_ant_steps(
                ui,
                palette,
                &["确认改动", &format!("{verb}配置"), "完成"],
                step_idx,
                prompt.stage == PromptStage::Failed,
            );
            ui.add_space(16.0);

            match prompt.stage {
                PromptStage::Confirm => {
                    for line in self.client_confirm_lines(&prompt.target, prompt.action) {
                        ui.label(
                            RichText::new(format!("• {line}"))
                                .size(13.0)
                                .color(palette.text_primary),
                        );
                        ui.add_space(4.0);
                    }
                    let paths = self
                        .clients
                        .iter()
                        .find(|c| c.target == prompt.target)
                        .map(|c| c.paths.clone())
                        .unwrap_or_default();
                    if !paths.is_empty() {
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                for p in &paths {
                                    ui.label(
                                        RichText::new(p)
                                            .monospace()
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if prompt.action == ClientActionKind::Restore {
                                if ant_solid_danger_btn(
                                    ui,
                                    palette,
                                    &format!("开始{verb}"),
                                    true,
                                    Some(Icon::Zap),
                                )
                                .clicked()
                                {
                                    trigger_run = Some((prompt.target.clone(), prompt.action));
                                }
                            } else if ant_button(
                                ui,
                                palette,
                                &format!("开始{verb}"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Zap),
                            )
                            .clicked()
                            {
                                trigger_run = Some((prompt.target.clone(), prompt.action));
                            }
                            if ant_button(
                                ui,
                                palette,
                                "取消",
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                close_now = true;
                            }
                        });
                    });
                }
                PromptStage::Running => {
                    let latest = self
                        .progress_lines
                        .last()
                        .cloned()
                        .unwrap_or_else(|| format!("正在{verb}配置文件…"));
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(strong(latest, 13.5).color(palette.primary));
                    });
                    if !self.progress_lines.is_empty() {
                        ui.add_space(10.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt(egui::Id::NULL.with("proxy_client_progress_scroll"))
                                    .max_height(180.0)
                                    .stick_to_bottom(true)
                                    .show(ui, |ui| {
                                        for line in &self.progress_lines {
                                            ui.label(
                                                RichText::new(line)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                            });
                    }
                }
                PromptStage::Failed => {
                    ui.label(
                        strong(format!("{} 配置{verb}失败", meta.name), 15.0)
                            .color(palette.danger),
                    );
                    if let Some(ref err) = prompt.error {
                        ui.add_space(4.0);
                        ui.label(RichText::new(err).size(13.0).color(palette.danger));
                    }
                    if !self.progress_lines.is_empty() {
                        ui.add_space(10.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt(egui::Id::NULL.with("proxy_client_fail_scroll"))
                                    .max_height(160.0)
                                    .show(ui, |ui| {
                                        let tail_start = self.progress_lines.len().saturating_sub(16);
                                        for line in &self.progress_lines[tail_start..] {
                                            ui.label(
                                                RichText::new(line)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                            });
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ant_button(
                                ui,
                                palette,
                                "重试",
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Refresh),
                            )
                            .clicked()
                            {
                                trigger_run = Some((prompt.target.clone(), prompt.action));
                            }
                            if ant_button(
                                ui,
                                palette,
                                "复制日志",
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Copy),
                            )
                            .clicked()
                            {
                                let mut parts = vec![
                                    format!("[{}] 配置{verb}失败", meta.name),
                                    format!("错误：{}", prompt.error.as_deref().unwrap_or("")),
                                ];
                                if !self.progress_lines.is_empty() {
                                    parts.push("--- 详细日志 ---".to_string());
                                    parts.extend(self.progress_lines.clone());
                                }
                                let _ = copy_to_clipboard(&parts.join("\n"));
                                toast("success", "日志已复制");
                            }
                            if ant_button(
                                ui,
                                palette,
                                "关闭",
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                close_now = true;
                            }
                        });
                    });
                }
                PromptStage::Done => {
                    ui.label(
                        strong(format!("{} 配置已{verb}", meta.name), 15.0)
                            .color(palette.success),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(meta.restart_hint)
                            .size(13.0)
                            .color(palette.text_muted),
                    );

                    if prompt.action == ClientActionKind::Apply {
                        if let Some(ref cmd) = prompt.command {
                            ui.add_space(10.0);
                            Frame::new()
                                .fill(palette.bg_code)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("终端执行：")
                                                .size(12.5)
                                                .color(palette.text_muted),
                                        );
                                        ui.label(
                                            RichText::new(cmd)
                                                .monospace()
                                                .size(12.5)
                                                .color(palette.text_primary),
                                        );
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if ant_button(
                                                ui,
                                                palette,
                                                "",
                                                BtnKind::Text,
                                                BtnSize::Small,
                                                Some(Icon::Copy),
                                            )
                                            .clicked()
                                            {
                                                let _ = copy_to_clipboard(cmd);
                                                toast("success", "命令已复制");
                                            }
                                        });
                                    });
                                });
                        }
                    }

                    if let Some(ref warn) = prompt.warning {
                        ui.add_space(10.0);
                        ant_inline_alert(ui, palette, TagColor::Warning, warn);
                    }

                    ui.add_space(16.0);
                    let open_verb = if meta.is_cli {
                        "打开终端运行"
                    } else if self
                        .clients
                        .iter()
                        .find(|c| c.target == prompt.target)
                        .and_then(|c| c.app_running)
                        == Some(true)
                    {
                        "重启"
                    } else {
                        "打开"
                    };
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.add_enabled_ui(!self.launching_client, |ui| {
                                if ant_button(
                                    ui,
                                    palette,
                                    &format!("立即{open_verb} {}", meta.name),
                                    BtnKind::Primary,
                                    BtnSize::Middle,
                                    Some(Icon::ExternalLink),
                                )
                                .clicked()
                                {
                                    self.trigger_open_client(&prompt.target);
                                }
                                if ant_button(
                                    ui,
                                    palette,
                                    "稍后自己来",
                                    BtnKind::Default,
                                    BtnSize::Middle,
                                    None,
                                )
                                .clicked()
                                {
                                    close_now = true;
                                }
                            });
                        });
                    });
                }
            }
        });

        if let Some((t, act)) = trigger_run {
            self.execute_client_prompt(t, act);
        } else if (!open && prompt.stage != PromptStage::Running) || close_now {
            self.client_prompt = None;
        }
    }

    fn render_log_detail_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(log_id) = self.selected_log_id else {
            return;
        };
        let Some(entry) = self.logs.iter().find(|e| e.id == log_id).cloned() else {
            self.selected_log_id = None;
            return;
        };

        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");
        let mut open = true;

        modal_window(ctx, "proxy_log_detail_modal", "请求详情", 820.0, &mut open, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::NULL.with("proxy_log_detail_scroll"))
                .max_height(520.0)
                .show(ui, |ui| {
                    let (st_text, _) = log_state_badge(&entry.state, palette);
                    let status_val = format!(
                        "{st_text}（HTTP {}）",
                        entry
                            .http_status
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "-".to_string())
                    );
                    let proto_val = format!(
                        "{} {}",
                        entry.protocol,
                        if entry.stream { "流式" } else { "非流式" }
                    );
                    let kiro_model_val = format!(
                        "{} · {}",
                        entry.kiro_model,
                        entry
                            .effort
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or("上游默认档位")
                    );
                    let account_val = entry
                        .account_email
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|e| display_email(e, mask_acc_email))
                        .unwrap_or_else(|| "-".to_string());
                    let dur_val = entry
                        .duration_ms
                        .map(|d| format!("{d}ms"))
                        .unwrap_or_else(|| "-".to_string());
                    let ft_val = match entry.first_token_ms {
                        Some(ft) => {
                            let segs = first_token_segments(&entry);
                            if segs.is_empty() {
                                format!("{ft}ms")
                            } else {
                                format!("{ft}ms（{segs}）")
                            }
                        }
                        None => "-".to_string(),
                    };
                    let token_val = format!(
                        "入 {} / 出 {}",
                        entry
                            .input_tokens
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                        entry
                            .output_tokens
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| "-".to_string())
                    );
                    let est_suffix = if entry.cache_estimated == Some(true) {
                        " (估算)"
                    } else {
                        ""
                    };
                    let cache_val = format!(
                        "读 {} / 写 {}{est_suffix}",
                        entry
                            .cache_read_tokens
                            .map(|v| format!("{}{v}", if entry.cache_estimated == Some(true) { "~" } else { "" }))
                            .unwrap_or_else(|| "-".to_string()),
                        entry
                            .cache_write_tokens
                            .map(|v| format!("{}{v}", if entry.cache_estimated == Some(true) { "~" } else { "" }))
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    let client_val = entry.client.clone().unwrap_or_else(|| "-".to_string());
                    let session_val = session_action_label(entry.session_action.as_deref()).to_string();
                    let credit_val = entry
                        .credits
                        .map(|c| format_credits(Some(c), true))
                        .unwrap_or_else(|| "-".to_string());

                    let pairs: Vec<(&str, String)> = vec![
                        ("时间", format_full_datetime(Some(entry.at))),
                        ("状态", status_val),
                        ("协议", proto_val),
                        ("路径", entry.path.clone()),
                        ("客户端", client_val),
                        ("会话粘连", session_val),
                        ("客户端模型", entry.model.clone()),
                        ("实际模型", kiro_model_val),
                        ("账号", account_val),
                        ("尝试次数", entry.attempts.to_string()),
                        ("耗时", dur_val),
                        ("首字", ft_val),
                        ("输入类型", input_types_label(&entry.input_types)),
                        ("输出类型", output_types_label(&entry.output_types, &entry.state)),
                        ("Token", token_val),
                        ("缓存 Token", cache_val),
                        ("积分", credit_val),
                    ];

                    // Bordered 2-column descriptions table (Ant Descriptions bordered)
                    Frame::new()
                        .fill(palette.bg_card)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| {
                            let w = ui.available_width();
                            let half = w * 0.5;
                            let lbl_w = 96.0;
                            let val_w = (half - lbl_w).max(100.0);

                            for (r_idx, row_pair) in pairs.chunks(2).enumerate() {
                                if r_idx > 0 {
                                    paint_hairline_divider(ui, palette.border);
                                }
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    for (c_idx, (k, v)) in row_pair.iter().enumerate() {
                                        if c_idx > 0 {
                                            paint_vertical_divider(ui, palette.border);
                                        }
                                        Frame::new()
                                            .fill(palette.bg_block)
                                            .inner_margin(Margin::symmetric(10, 8))
                                            .show(ui, |ui| {
                                                ui.set_width(lbl_w - 20.0);
                                                ui.label(
                                                    RichText::new(*k)
                                                        .size(12.0)
                                                        .color(palette.text_muted),
                                                );
                                            });
                                        paint_vertical_divider(ui, palette.border);
                                        Frame::new()
                                            .inner_margin(Margin::symmetric(10, 8))
                                            .show(ui, |ui| {
                                                ui.set_width(val_w - 22.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(v)
                                                            .monospace()
                                                            .size(12.0)
                                                            .color(palette.text_primary),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                    }
                                });
                            }

                            // Span=2 full-width rows
                            if entry.state == "success" {
                                paint_hairline_divider(ui, palette.border);
                                let up_text = match entry.upstream_model.as_deref() {
                                    Some(m) if !m.is_empty() && m != "auto" => {
                                        if entry.kiro_model == "auto" {
                                            format!("{m}（auto 实际路由到的模型）")
                                        } else {
                                            m.to_string()
                                        }
                                    }
                                    Some(_) => "上游只回报了 auto，没有给出具体模型".to_string(),
                                    None => "上游没有回报具体模型".to_string(),
                                };
                                render_desc_span_row(ui, palette, lbl_w, "上游回报模型", &up_text);
                            }

                            paint_hairline_divider(ui, palette.border);
                            let ep_text = entry
                                .endpoint
                                .as_deref()
                                .map(|ep| format!("{}（{ep}）", endpoint_name(ep)))
                                .unwrap_or_else(|| "-".to_string());
                            render_desc_span_row(ui, palette, lbl_w, "上游端点", &ep_text);

                            let sd = stream_detail_text(&entry);
                            if !sd.is_empty() {
                                paint_hairline_divider(ui, palette.border);
                                render_desc_span_row(ui, palette, lbl_w, "流详情", &sd);
                            }

                            paint_hairline_divider(ui, palette.border);
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                Frame::new()
                                    .fill(palette.bg_block)
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.set_width(lbl_w - 20.0);
                                        ui.label(
                                            RichText::new("使用 Key")
                                                .size(12.0)
                                                .color(palette.text_muted),
                                        );
                                    });
                                paint_vertical_divider(ui, palette.border);
                                Frame::new()
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        if let Some(ref kv) = entry.key_value {
                                            if dashed_copy_text(
                                                ui,
                                                palette,
                                                kv,
                                                12.0,
                                                false,
                                                palette.text_primary,
                                            )
                                            .on_hover_text("点击复制完整 API Key")
                                            .clicked()
                                            {
                                                let _ = copy_to_clipboard(kv);
                                                toast("success", "API Key 已复制");
                                            }
                                        } else if let Some(ref kn) = entry.key_name {
                                            ui.label(
                                                RichText::new(kn)
                                                    .size(12.0)
                                                    .color(palette.text_primary),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new("未带 Key（未开启强制校验时允许）")
                                                    .size(12.0)
                                                    .color(palette.text_muted),
                                            );
                                        }
                                    });
                            });
                        });

                    if !entry.retries.is_empty() {
                        ui.add_space(12.0);
                        ui.label(strong("重试过程", 13.0).color(palette.text_primary));
                        ui.add_space(4.0);
                        for line in &entry.retries {
                            ui.label(
                                RichText::new(line)
                                    .size(12.0)
                                    .color(palette.tag(TagColor::Warning).2),
                            );
                        }
                    }

                    if let Some(ref err) = entry.error {
                        ui.add_space(12.0);
                        ui.label(strong("错误", 13.0).color(palette.text_primary));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(err)
                                .monospace()
                                .size(12.0)
                                .color(palette.danger),
                        );
                    }
                });
        });

        if !open {
            self.selected_log_id = None;
        }
    }
}

// ============ 本地 Ant Design 控件与绘制辅助 ============

fn paint_hairline_divider(ui: &mut egui::Ui, color: Color32) {
    let w = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .line_segment([rect.left_center(), rect.right_center()], Stroke::new(1.0, color));
    }
}

fn paint_vertical_divider(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 18.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .line_segment([rect.center_top(), rect.center_bottom()], Stroke::new(1.0, color));
    }
}

fn ant_card_headered(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    title: &str,
    subtitle: &str,
    extra_fn: impl FnOnce(&mut egui::Ui),
    body_fn: impl FnOnce(&mut egui::Ui),
) {
    Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .shadow(Shadow::NONE)
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(20, 12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(strong(title, 15.0).color(palette.text_primary));
                        if !subtitle.is_empty() {
                            ui.label(
                                RichText::new(subtitle)
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            extra_fn(ui);
                        });
                    });
                });
            paint_hairline_divider(ui, palette.border_secondary);
            Frame::new()
                .inner_margin(Margin::symmetric(20, 16))
                .show(ui, body_fn);
        });
}

fn form_field(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    controls: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = FORM_GAP;
        let (lbl_rect, _) =
            ui.allocate_exact_size(Vec2::new(FORM_LABEL_W, 30.0), Sense::hover());
        if ui.is_rect_visible(lbl_rect) {
            let font = FontId::new(13.0, FontFamily::Name("bold".into()));
            let g = ui
                .painter()
                .layout_no_wrap(label.to_string(), font, palette.text_primary);
            ui.painter().galley(
                pos2(lbl_rect.min.x, lbl_rect.center().y - g.size().y * 0.5),
                g,
                palette.text_primary,
            );
        }
        ui.horizontal_wrapped(controls);
    });
}

fn form_hint(ui: &mut egui::Ui, palette: &ThemePalette, text: &str, is_warn: bool) {
    ui.add_space(4.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_exact_size(Vec2::new(FORM_INDENT, 1.0), Sense::hover());
        let col = if is_warn {
            palette.tag(TagColor::Warning).2
        } else {
            palette.text_muted
        };
        ui.allocate_ui(Vec2::new(ui.available_width().max(100.0), 0.0), |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(col)).wrap());
        });
    });
}

fn inline_link(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    size: f32,
    enabled: bool,
) -> egui::Response {
    let font = FontId::proportional(size);
    let fg = if enabled {
        palette.primary
    } else {
        palette.text_disabled
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
    let sz = galley.size();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(sz.x, sz.y.max(20.0)), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let draw_col = if !enabled {
            palette.text_disabled
        } else if resp.hovered() {
            palette.primary_hover
        } else {
            palette.primary
        };
        let g = ui.painter().layout_no_wrap(label.to_string(), font, draw_col);
        ui.painter().galley(
            pos2(rect.min.x, rect.center().y - g.size().y * 0.5),
            g,
            draw_col,
        );
    }
    resp
}

fn dashed_copy_text(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    text: &str,
    size: f32,
    bold_mono: bool,
    base_color: Color32,
) -> egui::Response {
    let font = FontId::new(
        size,
        if bold_mono {
            FontFamily::Monospace
        } else {
            FontFamily::Proportional
        },
    );
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), base_color);
    let sz = galley.size();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(sz.x, sz.y + 3.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let fg = if resp.hovered() {
            palette.primary
        } else {
            base_color
        };
        let line_col = if resp.hovered() {
            palette.primary
        } else {
            palette.text_muted
        };
        let g = ui.painter().layout_no_wrap(text.to_string(), font, fg);
        let text_pos = pos2(rect.min.x, rect.min.y);
        ui.painter().galley(text_pos, g, fg);
        let y = rect.max.y - 1.0;
        ui.painter().add(Shape::dashed_line(
            &[pos2(rect.min.x, y), pos2(rect.max.x, y)],
            Stroke::new(1.0, line_col),
            3.0,
            2.0,
        ));
    }
    resp
}

fn dashed_help_label(ui: &mut egui::Ui, palette: &ThemePalette, text: &str, tooltip: &str) {
    let font = FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), palette.text_primary);
    let sz = galley.size();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(sz.x, sz.y + 3.0), Sense::hover());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Help);
    }
    if ui.is_rect_visible(rect) {
        ui.painter()
            .galley(rect.min, galley, palette.text_primary);
        let y = rect.max.y - 1.0;
        ui.painter().add(Shape::dashed_line(
            &[pos2(rect.min.x, y), pos2(rect.max.x, y)],
            Stroke::new(1.0, palette.border_control),
            3.0,
            2.0,
        ));
    }
    let _ = resp.on_hover_text(tooltip);
}

fn ant_solid_danger_btn(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    enabled: bool,
    icon: Option<Icon>,
) -> egui::Response {
    let height = 32.0;
    let pad_x = 15.0;
    let icon_sz = 14.0;
    let gap = if icon.is_some() && !label.is_empty() { 6.0 } else { 0.0 };
    let font = FontId::proportional(14.0);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let content_w = if icon.is_some() {
        icon_sz + gap + measure.size().x
    } else {
        measure.size().x
    };
    let w = (pad_x * 2.0 + content_w).max(height);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let base = if !enabled {
            Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 120)
        } else if resp.hovered() {
            Color32::from_rgb(
                palette.danger.r().saturating_add(16),
                palette.danger.g().saturating_add(24),
                palette.danger.b().saturating_add(24),
            )
        } else {
            palette.danger
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), base);
        let mut cur_x = rect.center().x - content_w * 0.5;
        if let Some(ic) = icon {
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - icon_sz * 0.5),
                Vec2::splat(icon_sz),
            );
            paint_icon(ui.painter(), ir, ic, Color32::WHITE);
            cur_x += icon_sz + gap;
        }
        let g = ui.painter().layout_no_wrap(label.to_string(), font, Color32::WHITE);
        ui.painter().galley(
            pos2(cur_x, rect.center().y - g.size().y * 0.5),
            g,
            Color32::WHITE,
        );
    }
    resp
}

fn ant_radio_button_group(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    options: &[(&'static str, &str)],
    current: &str,
) -> Option<&'static str> {
    let mut clicked_val = None;
    let height = 32.0;
    let font = FontId::proportional(13.5);
    let pad_x = 15.0;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let len = options.len();
        for (i, &(val, label)) in options.iter().enumerate() {
            let active = val == current;
            let measure = ui
                .painter()
                .layout_no_wrap(label.to_string(), font.clone(), palette.text_primary);
            let w = measure.size().x + pad_x * 2.0;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if ui.is_rect_visible(rect) {
                let r_left = if i == 0 { 6 } else { 0 };
                let r_right = if i + 1 == len { 6 } else { 0 };
                let cr = CornerRadius {
                    nw: r_left,
                    sw: r_left,
                    ne: r_right,
                    se: r_right,
                };
                let (fill, border, fg) = if active {
                    let c = if resp.hovered() {
                        palette.primary_hover
                    } else {
                        palette.primary
                    };
                    (c, c, Color32::WHITE)
                } else {
                    let fg = if resp.hovered() {
                        palette.primary
                    } else {
                        palette.text_primary
                    };
                    (palette.bg_card, palette.border_control, fg)
                };
                ui.painter()
                    .rect(rect, cr, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
                let g = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
                ui.painter().galley(
                    pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5),
                    g,
                    fg,
                );
            }
            if resp.clicked() && !active {
                clicked_val = Some(val);
            }
        }
    });

    clicked_val
}

fn ant_boxed_radio_group(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    options: &[(&'static str, &str)],
    current: &str,
) -> Option<&'static str> {
    let mut clicked_val = None;
    let height = 30.0;
    let font = FontId::proportional(13.0);

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for &(val, label) in options {
            let active = val == current;
            let measure = ui
                .painter()
                .layout_no_wrap(label.to_string(), font.clone(), palette.text_primary);
            let w = 12.0 + 16.0 + 8.0 + measure.size().x + 12.0;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if ui.is_rect_visible(rect) {
                let fill = if active {
                    palette.primary_soft
                } else {
                    palette.bg_card
                };
                let border = if active || resp.hovered() {
                    palette.primary
                } else {
                    palette.border
                };
                ui.painter().rect(
                    rect,
                    CornerRadius::same(6),
                    fill,
                    Stroke::new(1.0, border),
                    egui::StrokeKind::Inside,
                );
                let circle_c = pos2(rect.min.x + 12.0 + 7.5, rect.center().y);
                if active {
                    ui.painter().circle_filled(circle_c, 7.5, palette.primary);
                    ui.painter().circle_filled(circle_c, 3.0, Color32::WHITE);
                } else {
                    ui.painter().circle(
                        circle_c,
                        7.5,
                        palette.bg_card,
                        Stroke::new(
                            1.0,
                            if resp.hovered() {
                                palette.primary
                            } else {
                                palette.border_control
                            },
                        ),
                    );
                }
                let g = ui
                    .painter()
                    .layout_no_wrap(label.to_string(), font.clone(), palette.text_primary);
                ui.painter().galley(
                    pos2(rect.min.x + 12.0 + 16.0 + 6.0, rect.center().y - g.size().y * 0.5),
                    g,
                    palette.text_primary,
                );
            }
            if resp.clicked() && !active {
                clicked_val = Some(val);
            }
        }
    });

    clicked_val
}

fn ant_checkbox(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    checked: &mut bool,
    label: &str,
) -> egui::Response {
    let font = FontId::proportional(13.5);
    let g = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), palette.text_primary);
    let box_sz = 16.0;
    let w = box_sz + 8.0 + g.size().x;
    let h = 24.0;
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *checked = !*checked;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let box_rect = Rect::from_min_size(
            pos2(rect.min.x, rect.center().y - box_sz * 0.5),
            Vec2::splat(box_sz),
        );
        if *checked {
            let fill = if resp.hovered() {
                palette.primary_hover
            } else {
                palette.primary
            };
            ui.painter()
                .rect_filled(box_rect, CornerRadius::same(4), fill);
            let p = box_rect;
            ui.painter().add(Shape::line(
                vec![
                    pos2(p.min.x + 3.5, p.center().y + 0.5),
                    pos2(p.center().x - 1.0, p.max.y - 4.0),
                    pos2(p.max.x - 3.5, p.min.y + 4.0),
                ],
                Stroke::new(1.8, Color32::WHITE),
            ));
        } else {
            let border = if resp.hovered() {
                palette.primary
            } else {
                palette.border_control
            };
            ui.painter().rect(
                box_rect,
                CornerRadius::same(4),
                palette.bg_card,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
        }
        ui.painter().galley(
            pos2(box_rect.max.x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
    }
    resp
}

fn ant_radio_line(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    selected: bool,
    mono_title: &str,
    muted_desc: &str,
) -> egui::Response {
    let f_mono = FontId::monospace(13.0);
    let f_desc = FontId::proportional(13.0);
    let g1 = ui
        .painter()
        .layout_no_wrap(mono_title.to_string(), f_mono.clone(), palette.text_primary);
    let g2 = ui
        .painter()
        .layout_no_wrap(muted_desc.to_string(), f_desc.clone(), palette.text_muted);
    let w = 16.0 + 8.0 + g1.size().x + 12.0 + g2.size().x;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let cc = pos2(rect.min.x + 8.0, rect.center().y);
        if selected {
            ui.painter().circle_filled(cc, 7.5, palette.primary);
            ui.painter().circle_filled(cc, 3.0, Color32::WHITE);
        } else {
            ui.painter().circle(
                cc,
                7.5,
                palette.bg_card,
                Stroke::new(
                    1.0,
                    if resp.hovered() {
                        palette.primary
                    } else {
                        palette.border_control
                    },
                ),
            );
        }
        let x1 = rect.min.x + 24.0;
        ui.painter()
            .galley(pos2(x1, rect.center().y - g1.size().y * 0.5), g1, palette.text_primary);
        let x2 = x1 + ui.painter().layout_no_wrap(mono_title.to_string(), f_mono, palette.text_primary).size().x + 12.0;
        ui.painter()
            .galley(pos2(x2, rect.center().y - g2.size().y * 0.5), g2, palette.text_muted);
    }
    resp
}

fn ant_text_input(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    buf: &mut String,
    width: f32,
    hint: &str,
) -> egui::Response {
    let mut inner_resp: Option<egui::Response> = None;
    Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border_control))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((width - 22.0).max(40.0));
            ui.set_min_height(18.0);
            let r = ui.add(
                egui::TextEdit::singleline(buf)
                    .frame(Frame::NONE)
                    .desired_width((width - 22.0).max(40.0))
                    .hint_text(hint),
            );
            inner_resp = Some(r);
        });
    inner_resp.unwrap()
}

fn ant_input_number(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    buf: &mut String,
    min: u64,
    max: u64,
    width: f32,
    placeholder: &str,
) -> bool {
    let mut committed = false;
    Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border_control))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width((width - 22.0).max(40.0));
            ui.set_min_height(18.0);
            let resp = ui.add(
                egui::TextEdit::singleline(buf)
                    .frame(Frame::NONE)
                    .desired_width((width - 22.0).max(40.0))
                    .hint_text(placeholder),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if resp.lost_focus() || enter {
                if let Ok(v) = buf.trim().parse::<u64>() {
                    *buf = v.clamp(min, max).to_string();
                }
                committed = true;
            }
        });
    committed
}

fn ant_select_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    width: f32,
    text: &str,
    placeholder: &str,
    open: bool,
) -> (Rect, egui::Response) {
    let height = 32.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let border = if open || resp.hovered() {
            palette.primary
        } else {
            palette.border_control
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            palette.bg_card,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let (lbl, col) = if text.is_empty() {
            (placeholder, palette.text_muted)
        } else {
            (text, palette.text_primary)
        };
        let mut g = ui
            .painter()
            .layout_no_wrap(lbl.to_string(), FontId::proportional(13.5), col);
        if g.size().x > width - 36.0 {
            let mut job = egui::text::LayoutJob::simple_singleline(
                lbl.to_string(),
                FontId::proportional(13.5),
                col,
            );
            job.wrap.max_width = (width - 36.0).max(40.0);
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
            g = ui.painter().layout_job(job);
        }
        ui.painter()
            .galley(pos2(rect.min.x + 11.0, rect.center().y - g.size().y * 0.5), g, col);

        // Down chevron
        let cx = rect.max.x - 14.0;
        let cy = rect.center().y;
        ui.painter().add(Shape::line(
            vec![pos2(cx - 3.5, cy - 1.5), pos2(cx, cy + 2.0), pos2(cx + 3.5, cy - 1.5)],
            Stroke::new(1.3, palette.text_muted),
        ));
    }
    (rect, resp)
}

fn ant_multi_select_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    width: f32,
    chips: &[String],
    placeholder: &str,
    open: bool,
) -> (Rect, bool, Option<usize>) {
    let height = 32.0;
    let mut clicked_box = false;
    let mut remove_idx: Option<usize> = None;

    let frame_resp = Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(
            1.0,
            if open { palette.primary } else { palette.border_control },
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 4))
        .show(ui, |ui| {
            ui.set_width((width - 14.0).max(80.0));
            ui.set_min_height(height - 10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if chips.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(placeholder)
                            .size(13.0)
                            .color(palette.text_muted),
                    );
                } else {
                    let max_chips_w = (width - 68.0).max(60.0);
                    let mut used_w = 0.0_f32;
                    let mut shown_count = 0usize;
                    for (idx, chip) in chips.iter().enumerate() {
                        let font = FontId::proportional(12.0);
                        let g = ui.painter().layout_no_wrap(
                            chip.clone(),
                            font.clone(),
                            palette.text_primary,
                        );
                        let cw = (g.size().x + 24.0).min(max_chips_w);
                        if shown_count > 0 && used_w + cw > max_chips_w {
                            break;
                        }
                        used_w += cw + 4.0;
                        shown_count += 1;
                        let (cr, c_resp) =
                            ui.allocate_exact_size(Vec2::new(cw, 22.0), Sense::click());
                        if ui.is_rect_visible(cr) {
                            ui.painter().rect(
                                cr,
                                CornerRadius::same(4),
                                palette.bg_block,
                                Stroke::new(1.0, palette.border),
                                egui::StrokeKind::Inside,
                            );
                            let mut job = egui::text::LayoutJob::simple_singleline(
                                chip.clone(),
                                font,
                                palette.text_primary,
                            );
                            job.wrap.max_width = (cw - 24.0).max(20.0);
                            job.wrap.max_rows = 1;
                            job.wrap.break_anywhere = true;
                            let tg = ui.painter().layout_job(job);
                            ui.painter().galley(
                                pos2(cr.min.x + 6.0, cr.center().y - tg.size().y * 0.5),
                                tg,
                                palette.text_primary,
                            );
                            let x_rect = Rect::from_min_size(
                                pos2(cr.max.x - 16.0, cr.min.y + 3.0),
                                Vec2::splat(16.0),
                            );
                            ui.painter().text(
                                x_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "×",
                                FontId::proportional(12.0),
                                palette.text_muted,
                            );
                        }
                        if c_resp.clicked() {
                            if let Some(p) = c_resp.interact_pointer_pos() {
                                if p.x >= cr.max.x - 18.0 {
                                    remove_idx = Some(idx);
                                } else {
                                    clicked_box = true;
                                }
                            }
                        }
                    }
                    if chips.len() > shown_count {
                        ui.label(
                            RichText::new(format!("+{}…", chips.len() - shown_count))
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    }
                }
            });
        });

    let rect = frame_resp.response.rect;
    // Paint right chevron
    let cx = rect.max.x - 14.0;
    let cy = rect.center().y;
    ui.painter().add(Shape::line(
        vec![pos2(cx - 3.5, cy - 1.5), pos2(cx, cy + 2.0), pos2(cx + 3.5, cy - 1.5)],
        Stroke::new(1.3, palette.text_muted),
    ));

    if remove_idx.is_none() {
        let box_resp = ui.interact(
            rect,
            ui.make_persistent_id(("multi_sel", placeholder)),
            Sense::click(),
        );
        if box_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if box_resp.clicked() {
            clicked_box = true;
        }
    }

    (rect, clicked_box, remove_idx)
}

fn select_option_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let w = ui.available_width().max(80.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let bg = if selected {
            palette.primary_soft
        } else if enabled && resp.hovered() {
            palette.fill_hover
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), bg);
        }
        let fg = if !enabled {
            palette.text_disabled
        } else if selected {
            palette.primary
        } else {
            palette.text_primary
        };
        let font = if selected {
            FontId::new(12.5, FontFamily::Name("bold".into()))
        } else {
            FontId::proportional(12.5)
        };
        let text_clip = Rect::from_min_max(
            pos2(rect.min.x + 8.0, rect.min.y),
            pos2(
                rect.max.x - if selected { 22.0 } else { 8.0 },
                rect.max.y,
            ),
        );
        let g = ui.painter().layout_no_wrap(label.to_string(), font, fg);
        ui.painter().with_clip_rect(text_clip).galley(
            pos2(rect.min.x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            fg,
        );
        if selected {
            let check_r = Rect::from_min_size(
                pos2(rect.max.x - 18.0, rect.center().y - 6.0),
                Vec2::splat(12.0),
            );
            paint_icon(ui.painter(), check_r, Icon::Check, palette.primary);
        }
    }
    resp
}

fn cascader_model_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    active: bool,
    has_children: bool,
) -> egui::Response {
    let w = ui.available_width().max(80.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let bg = if active {
            palette.primary_soft
        } else if resp.hovered() {
            palette.fill_hover
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), bg);
        }
        let fg = if active {
            palette.primary
        } else {
            palette.text_primary
        };
        let font = if active {
            FontId::new(12.5, FontFamily::Name("bold".into()))
        } else {
            FontId::proportional(12.5)
        };
        let text_clip = Rect::from_min_max(
            pos2(rect.min.x + 8.0, rect.min.y),
            pos2(
                rect.max.x - if has_children { 22.0 } else { 8.0 },
                rect.max.y,
            ),
        );
        let g = ui.painter().layout_no_wrap(label.to_string(), font, fg);
        ui.painter().with_clip_rect(text_clip).galley(
            pos2(rect.min.x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            fg,
        );
        if has_children {
            let ir = Rect::from_min_size(
                pos2(rect.max.x - 18.0, rect.center().y - 6.0),
                Vec2::splat(12.0),
            );
            paint_icon(ui.painter(), ir, Icon::ChevronRight, palette.text_muted);
        }
    }
    resp
}

fn ant_inline_alert(ui: &mut egui::Ui, palette: &ThemePalette, color: TagColor, text: &str) {
    let (bg, border, _) = palette.tag(color);
    let icon_col = match color {
        TagColor::Error => palette.danger,
        TagColor::Warning => palette.warning,
        TagColor::Success => palette.success,
        _ => palette.info,
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                ui.painter().circle_filled(ir.center(), 7.5, icon_col);
                ui.painter().text(
                    ir.center(),
                    egui::Align2::CENTER_CENTER,
                    "!",
                    FontId::new(11.0, FontFamily::Name("bold".into())),
                    Color32::WHITE,
                );
                ui.label(RichText::new(text).size(12.5).color(palette.text_primary));
            });
        });
}

fn render_ant_steps(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    labels: &[&str],
    current: usize,
    is_error: bool,
) {
    ui.horizontal(|ui| {
        let total = labels.len();
        for (i, lbl) in labels.iter().enumerate() {
            let done = i < current;
            let active = i == current;
            let err = active && is_error;
            let (circle_bg, circle_stroke, circle_fg, text_col) = if err {
                (palette.danger, palette.danger, Color32::WHITE, palette.danger)
            } else if done {
                (
                    palette.primary_soft,
                    palette.primary,
                    palette.primary,
                    palette.text_primary,
                )
            } else if active {
                (
                    palette.primary,
                    palette.primary,
                    Color32::WHITE,
                    palette.text_primary,
                )
            } else {
                (
                    Color32::TRANSPARENT,
                    palette.border_control,
                    palette.text_muted,
                    palette.text_muted,
                )
            };

            let (cr, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
            if ui.is_rect_visible(cr) {
                ui.painter().circle(
                    cr.center(),
                    10.5,
                    circle_bg,
                    Stroke::new(1.0, circle_stroke),
                );
                if done {
                    paint_icon(ui.painter(), cr.shrink(5.0), Icon::Check, circle_fg);
                } else {
                    let step_num = (i + 1).to_string();
                    ui.painter().text(
                        cr.center(),
                        egui::Align2::CENTER_CENTER,
                        if err { "×" } else { &step_num },
                        FontId::proportional(11.5),
                        circle_fg,
                    );
                }
            }
            ui.label(
                if active {
                    strong(*lbl, 13.0).color(text_col)
                } else {
                    RichText::new(*lbl).size(13.0).color(text_col)
                },
            );
            if i + 1 < total {
                let (lr, _) = ui.allocate_exact_size(Vec2::new(48.0, 22.0), Sense::hover());
                let line_col = if i < current {
                    palette.primary
                } else {
                    palette.border
                };
                ui.painter().line_segment(
                    [lr.left_center(), lr.right_center()],
                    Stroke::new(1.0, line_col),
                );
            }
        }
    });
}

fn render_desc_span_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    lbl_w: f32,
    label: &str,
    value: &str,
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        Frame::new()
            .fill(palette.bg_block)
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(lbl_w - 20.0);
                ui.label(RichText::new(label).size(12.0).color(palette.text_muted));
            });
        paint_vertical_divider(ui, palette.border);
        Frame::new()
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(value)
                            .size(12.0)
                            .color(palette.text_primary),
                    )
                    .wrap(),
                );
            });
    });
}

// ============ 客户端卡片 & 矢量品牌图标 ============

fn render_client_tile(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    meta: &ClientMeta,
    installed: bool,
    applied: bool,
    connection: Option<&ProxyClientConnection>,
    width: f32,
) -> egui::Response {
    let id = ui.make_persistent_id(("proxy_client_tile", meta.target));
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());

    let owned_by_relay = matches!(connection, Some(ProxyClientConnection::Relay { .. }));
    let border_col = if hovered {
        palette.primary
    } else if owned_by_relay {
        Color32::from_rgba_unmultiplied(palette.primary.r(), palette.primary.g(), palette.primary.b(), 140)
    } else if applied {
        Color32::from_rgba_unmultiplied(0x52, 0xc4, 0x1a, 115)
    } else {
        palette.border
    };
    let shadow = if hovered {
        hover_shadow(palette)
    } else {
        Shadow::NONE
    };

    let inner = Frame::new()
        .fill(palette.bg_block)
        .stroke(Stroke::new(1.0, border_col))
        .corner_radius(CornerRadius::same(12))
        .shadow(shadow)
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width((width - 30.0).max(140.0));
            ui.set_min_height(56.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;

                // 56x56 图标容器 (bg_card, radius 14)
                let (icon_box, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                if ui.is_rect_visible(icon_box) {
                    ui.painter()
                        .rect_filled(icon_box, CornerRadius::same(14), palette.bg_card);
                    let logo_rect = Rect::from_center_size(icon_box.center(), Vec2::splat(34.0));
                    paint_client_logo_in(ui.painter(), palette, meta.target, logo_rect, installed);
                }

                let text_area_w = (width - 30.0 - 56.0 - 12.0).max(60.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    // 给右上角角标留出 44px 宽度
                    let text_col = if installed {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    };
                    ui.allocate_ui(Vec2::new((text_area_w - 44.0).max(40.0), 20.0), |ui| {
                        ui.add(
                            egui::Label::new(strong(meta.name, 14.0).color(text_col)).truncate(),
                        );
                    });
                    ui.allocate_ui(Vec2::new(text_area_w, 18.0), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("提供商：{}", meta.vendor))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            )
                            .truncate(),
                        );
                    });
                });
            });
        });

    let tile_rect = inner.response.rect;
    // 右上角贴边状态角标 (.tile-badge: top 0, right 0, radius 0 11 0 8)
    let (badge_text, badge_tag): (String, TagColor) = match connection {
        Some(ProxyClientConnection::Relay { .. }) => {
            (t("relay.badgeOnRelayShort"), TagColor::Processing)
        }
        Some(ProxyClientConnection::Local) => (t("relay.badgeOnLocalShort"), TagColor::Success),
        None if !installed => (tr("proxy.notInstalled", "未安装"), TagColor::Default),
        None if applied => (t("relay.badgeOnLocalShort"), TagColor::Success),
        None => (tr("proxy.notConfigured", "未配置"), TagColor::Default),
    };
    let (badge_bg, _, badge_fg) = palette.tag(badge_tag);
    let badge_bg = if badge_tag == TagColor::Default {
        if palette.is_dark {
            Color32::from_rgba_unmultiplied(255, 255, 255, 16)
        } else {
            Color32::from_rgba_unmultiplied(0, 0, 0, 12)
        }
    } else {
        badge_bg
    };
    let badge_fg = if badge_tag == TagColor::Default {
        palette.text_muted
    } else {
        badge_fg
    };
    let badge_font = FontId::proportional(11.0);
    let bg_galley = ui
        .painter()
        .layout_no_wrap(badge_text, badge_font, badge_fg);
    let bw = bg_galley.size().x + 16.0;
    let bh = 20.0;
    let badge_rect = Rect::from_min_size(
        pos2(tile_rect.max.x - bw - 1.0, tile_rect.min.y + 1.0),
        Vec2::new(bw, bh),
    );
    if ui.is_rect_visible(badge_rect) {
        ui.painter().rect_filled(
            badge_rect,
            CornerRadius {
                nw: 0,
                ne: 11,
                sw: 8,
                se: 0,
            },
            badge_bg,
        );
        ui.painter().galley(
            pos2(
                badge_rect.center().x - bg_galley.size().x * 0.5,
                badge_rect.center().y - bg_galley.size().y * 0.5,
            ),
            bg_galley,
            badge_fg,
        );
    }

    let resp = ui.interact(tile_rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn paint_client_logo(ui: &mut egui::Ui, palette: &ThemePalette, target: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_client_logo_in(ui.painter(), palette, target, rect, true);
    }
}

fn paint_client_logo_in(
    painter: &egui::Painter,
    palette: &ThemePalette,
    target: &str,
    rect: Rect,
    installed: bool,
) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let pt = |nx: f32, ny: f32| pos2(c.x + (nx - 0.5) * s, c.y + (ny - 0.5) * s);
    let dim = |col: Color32| {
        if installed {
            col
        } else {
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 160)
        }
    };
    let mono_col = dim(palette.text_primary);

    match target {
        "claudeCode" | "claudeApp" => {
            // Claude starburst (Anthropic coral-orange)
            let col = dim(Color32::from_rgb(0xd9, 0x77, 0x57));
            let rays = 12;
            for i in 0..rays {
                let a = (i as f32) * std::f32::consts::TAU / (rays as f32);
                let len = if i % 2 == 0 { 0.42 } else { 0.34 };
                let p0 = c + vec2(a.cos(), a.sin()) * (s * 0.11);
                let p1 = c + vec2(a.cos(), a.sin()) * (s * len);
                painter.line_segment([p0, p1], Stroke::new((s * 0.085).max(1.8), col));
            }
            painter.circle_filled(c, s * 0.13, col);
        }
        "codex" | "codexApp" => {
            // OpenAI hexagonal knot
            let sw = (s * 0.075).max(1.5);
            let r_outer = s * 0.28;
            let r_ring = s * 0.19;
            for i in 0..6 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_3;
                let center_i = c + vec2(a.cos(), a.sin()) * (r_outer * 0.52);
                painter.circle_stroke(center_i, r_ring, Stroke::new(sw, mono_col));
            }
        }
        "deepseek" | "deepseekApp" => {
            // DeepSeek blue whale silhouette
            let col = dim(Color32::from_rgb(0x4d, 0x6b, 0xfe));
            let body = vec![
                pt(0.14, 0.56),
                pt(0.24, 0.32),
                pt(0.50, 0.24),
                pt(0.76, 0.36),
                pt(0.88, 0.26),
                pt(0.82, 0.52),
                pt(0.88, 0.72),
                pt(0.68, 0.68),
                pt(0.46, 0.78),
                pt(0.20, 0.72),
            ];
            painter.add(Shape::convex_polygon(body, col, Stroke::NONE));
            painter.circle_filled(pt(0.36, 0.48), s * 0.055, palette.bg_card);
        }
        "kiroIde" => {
            // Kiro purple rounded diamond / spark emblem
            let col = dim(Color32::from_rgb(0x8b, 0x5c, 0xf6));
            let pts = vec![
                pt(0.50, 0.10),
                pt(0.86, 0.50),
                pt(0.50, 0.90),
                pt(0.14, 0.50),
            ];
            painter.add(Shape::convex_polygon(pts, col, Stroke::NONE));
            let inner = vec![
                pt(0.50, 0.28),
                pt(0.68, 0.50),
                pt(0.50, 0.72),
                pt(0.32, 0.50),
            ];
            painter.add(Shape::convex_polygon(inner, palette.bg_card, Stroke::NONE));
        }
        "cursor" => {
            // Cursor 3D isometric cube
            let top = vec![pt(0.50, 0.12), pt(0.84, 0.31), pt(0.50, 0.50), pt(0.16, 0.31)];
            let left = vec![pt(0.16, 0.31), pt(0.50, 0.50), pt(0.50, 0.88), pt(0.16, 0.69)];
            let right = vec![pt(0.50, 0.50), pt(0.84, 0.31), pt(0.84, 0.69), pt(0.50, 0.88)];
            let c_top = Color32::from_rgba_unmultiplied(mono_col.r(), mono_col.g(), mono_col.b(), 80);
            let c_left = Color32::from_rgba_unmultiplied(mono_col.r(), mono_col.g(), mono_col.b(), 150);
            let c_right = mono_col;
            painter.add(Shape::convex_polygon(top, c_top, Stroke::NONE));
            painter.add(Shape::convex_polygon(left, c_left, Stroke::NONE));
            painter.add(Shape::convex_polygon(right, c_right, Stroke::NONE));
            let tri = vec![pt(0.50, 0.26), pt(0.72, 0.50), pt(0.50, 0.72)];
            painter.add(Shape::convex_polygon(tri, palette.bg_card, Stroke::NONE));
        }
        "vscode" => {
            // VS Code blue ribbon
            let col_main = dim(Color32::from_rgb(0x00, 0x7a, 0xcc));
            let col_light = dim(Color32::from_rgb(0x28, 0x99, 0xe8));
            let sw = (s * 0.14).max(2.4);
            painter.line_segment([pt(0.16, 0.36), pt(0.72, 0.84)], Stroke::new(sw, col_main));
            painter.line_segment([pt(0.16, 0.64), pt(0.72, 0.16)], Stroke::new(sw, col_light));
            painter.line_segment([pt(0.74, 0.16), pt(0.74, 0.84)], Stroke::new(sw * 1.15, col_main));
        }
        "workbuddy" => {
            // WorkBuddy mint rounded square + white buddy face
            let bg = dim(Color32::from_rgb(0x0e, 0xc7, 0xa8));
            painter.rect_filled(rect, CornerRadius::same((s * 0.22) as u8), bg);
            let face = vec![
                pt(0.24, 0.28),
                pt(0.38, 0.42),
                pt(0.62, 0.42),
                pt(0.76, 0.28),
                pt(0.82, 0.58),
                pt(0.70, 0.76),
                pt(0.30, 0.76),
                pt(0.18, 0.58),
            ];
            painter.add(Shape::convex_polygon(face, Color32::WHITE, Stroke::NONE));
            let eye_col = bg;
            painter.line_segment([pt(0.41, 0.52), pt(0.41, 0.63)], Stroke::new((s * 0.08).max(1.8), eye_col));
            painter.line_segment([pt(0.59, 0.52), pt(0.59, 0.63)], Stroke::new((s * 0.08).max(1.8), eye_col));
        }
        "qoder" => {
            // Qoder monochrome Q mark
            let sw = (s * 0.14).max(2.4);
            painter.circle_stroke(pt(0.48, 0.48), s * 0.27, Stroke::new(sw, mono_col));
            painter.line_segment([pt(0.54, 0.56), pt(0.82, 0.84)], Stroke::new(sw, mono_col));
        }
        "zcode" => {
            // ZCode stylized Z
            let sw = (s * 0.14).max(2.2);
            painter.line_segment([pt(0.18, 0.22), pt(0.82, 0.22)], Stroke::new(sw, mono_col));
            painter.line_segment([pt(0.80, 0.22), pt(0.20, 0.78)], Stroke::new(sw, mono_col));
            painter.line_segment([pt(0.18, 0.78), pt(0.82, 0.78)], Stroke::new(sw, mono_col));
        }
        "kimi" => {
            // Kimi <K> mark
            let blue = dim(Color32::from_rgb(0x34, 0x78, 0xc6));
            let sw = (s * 0.095).max(1.8);
            painter.add(Shape::line(
                vec![pt(0.28, 0.30), pt(0.12, 0.50), pt(0.28, 0.70)],
                Stroke::new(sw, blue),
            ));
            painter.add(Shape::line(
                vec![pt(0.72, 0.30), pt(0.88, 0.50), pt(0.72, 0.70)],
                Stroke::new(sw, blue),
            ));
            painter.line_segment([pt(0.40, 0.26), pt(0.40, 0.74)], Stroke::new(sw * 1.1, mono_col));
            painter.line_segment([pt(0.60, 0.26), pt(0.42, 0.50)], Stroke::new(sw * 1.1, mono_col));
            painter.line_segment([pt(0.42, 0.50), pt(0.62, 0.74)], Stroke::new(sw * 1.1, mono_col));
        }
        _ => {
            painter.circle_stroke(c, s * 0.32, Stroke::new(1.8, mono_col));
        }
    }
}

// ============ 统计格 & Ant 日志表 ============

fn render_stat_cell(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    width: f32,
    value: &str,
    suffix: Option<&str>,
    label: &str,
    num_color: Color32,
) {
    Frame::new()
        .fill(palette.bg_block)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 10))
        .show(ui, |ui| {
            ui.set_width((width - 16.0).max(60.0));
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if let Some(suf) = suffix {
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        value,
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::new(18.0, FontFamily::Name("bold".into())),
                            color: num_color,
                            ..Default::default()
                        },
                    );
                    job.append(
                        suf,
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::new(11.0, FontFamily::Name("bold".into())),
                            color: num_color,
                            ..Default::default()
                        },
                    );
                    ui.label(job);
                } else {
                    ui.label(strong(value, 18.0).color(num_color));
                }
                ui.label(RichText::new(label).size(12.0).color(palette.text_muted));
            });
        });
}

fn session_action_label(action: Option<&str>) -> &'static str {
    match action {
        Some("hit") => "命中",
        Some("assign") => "分配",
        Some("reassign") => "重分配",
        Some("off") => "关闭",
        Some(other) if !other.is_empty() => "粘连",
        _ => "-",
    }
}

fn compute_log_col_widths(table_w: f32) -> [f32; 9] {
    // [time, status, protocol+client, model, account+session, in+cache, out, duration, credits]
    const BASE: [f32; 9] = [132.0, 62.0, 134.0, 168.0, 166.0, 118.0, 82.0, 154.0, 64.0];
    let sum: f32 = BASE.iter().sum();
    let scale = (table_w / sum).max(0.75);
    let mut out = [0.0; 9];
    for (i, &b) in BASE.iter().enumerate() {
        out[i] = b * scale;
    }
    out
}

fn render_log_table_header(ui: &mut egui::Ui, palette: &ThemePalette, cols: &[f32; 9]) {
    let headers = [
        ("时间", Align::LEFT),
        ("状态", Align::LEFT),
        ("协议 / 客户端", Align::LEFT),
        ("模型", Align::LEFT),
        ("账号 / 会话", Align::LEFT),
        ("输入 / 缓存", Align::RIGHT),
        ("输出", Align::RIGHT),
        ("耗时", Align::LEFT),
        ("积分", Align::RIGHT),
    ];
    let total_w: f32 = cols.iter().sum();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 34.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(
            rect,
            CornerRadius {
                nw: 6,
                ne: 6,
                sw: 0,
                se: 0,
            },
            palette.bg_block,
        );
        let font = FontId::new(12.0, FontFamily::Name("bold".into()));
        let mut x = rect.min.x;
        for (i, (title, align)) in headers.iter().enumerate() {
            let cw = cols[i];
            let g = ui
                .painter()
                .layout_no_wrap((*title).to_string(), font.clone(), palette.text_muted);
            let tx = match *align {
                Align::RIGHT => x + cw - 8.0 - g.size().x,
                _ => x + 8.0,
            };
            ui.painter()
                .galley(pos2(tx, rect.center().y - g.size().y * 0.5), g, palette.text_muted);
            x += cw;
        }
    }
}

fn render_log_table_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    entry: &ProxyLogEntry,
    acc_text: &str,
    cols: &[f32; 9],
    selected: bool,
) -> egui::Response {
    let total_w: f32 = cols.iter().sum();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 36.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if !ui.is_rect_visible(rect) {
        return resp;
    }

    let bg = if selected {
        palette.primary_soft
    } else if resp.hovered() {
        palette.fill_hover
    } else if entry.state == "error" {
        Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 15)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
    }

    let p = ui.painter();
    let mut x = rect.min.x;

    // 0: 时间
    {
        let cw = cols[0];
        let g = p.layout_no_wrap(
            format_log_time(entry.at),
            FontId::monospace(11.5),
            palette.text_muted,
        );
        p.galley(pos2(x + 8.0, rect.center().y - g.size().y * 0.5), g, palette.text_muted);
        x += cw;
    }

    // 1: 状态 (borderless tag)
    {
        let cw = cols[1];
        let (st_text, tag_col) = log_state_tag(&entry.state);
        let (tbg, _, tfg) = palette.tag(tag_col);
        let g = p.layout_no_wrap(st_text.to_string(), FontId::proportional(11.5), tfg);
        let tw = g.size().x + 12.0;
        let th = 20.0;
        let tr = Rect::from_min_size(pos2(x + 8.0, rect.center().y - th * 0.5), Vec2::new(tw, th));
        p.rect_filled(tr, CornerRadius::same(5), tbg);
        p.galley(
            pos2(tr.center().x - g.size().x * 0.5, tr.center().y - g.size().y * 0.5),
            g,
            tfg,
        );
        x += cw;
    }

    // 2: 协议 / 客户端
    {
        let cw = cols[2];
        let mut kind = format!(
            "{} · {}",
            protocol_label(&entry.protocol),
            if entry.stream { "流" } else { "非流" }
        );
        if let Some(cli) = entry.client.as_deref().filter(|s| !s.is_empty()) {
            kind.push_str(&format!(" · {cli}"));
        }
        let mut job = egui::text::LayoutJob::simple_singleline(
            kind,
            FontId::proportional(11.5),
            palette.text_muted,
        );
        job.wrap.max_width = (cw - 14.0).max(40.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = p.layout_job(job);
        p.galley(pos2(x + 8.0, rect.center().y - g.size().y * 0.5), g, palette.text_muted);
        x += cw;
    }

    // 3: 模型
    {
        let cw = cols[3];
        let mut model_str = entry.kiro_model.clone();
        if entry.kiro_model == "auto" {
            if let Some(ref up) = entry.upstream_model {
                if up != "auto" && !up.is_empty() {
                    model_str.push_str(&format!(" → {up}"));
                }
            }
        }
        if let Some(eff) = entry.effort.as_deref().filter(|s| !s.is_empty()) {
            model_str.push_str(&format!(" · {eff}"));
        }
        let mut job = egui::text::LayoutJob::simple_singleline(
            model_str,
            FontId::monospace(12.0),
            palette.text_primary,
        );
        job.wrap.max_width = (cw - 14.0).max(40.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = p.layout_job(job);
        p.galley(
            pos2(x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
        x += cw;
    }

    // 4: 账号 / 会话粘连
    {
        let cw = cols[4];
        let mut text = acc_text.to_string();
        if let Some(act) = entry.session_action.as_deref().filter(|s| !s.is_empty() && *s != "off") {
            text.push_str(&format!(" [{}]", session_action_label(Some(act))));
        }
        let mut job = egui::text::LayoutJob::simple_singleline(
            text,
            FontId::proportional(12.0),
            palette.text_primary,
        );
        job.wrap.max_width = (cw - 14.0).max(40.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = p.layout_job(job);
        p.galley(
            pos2(x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
        x += cw;
    }

    // 5: 输入 / 缓存 Tokens (right; ~ prefix if cache_estimated == Some(true))
    {
        let cw = cols[5];
        let mut s = token_cell(entry.input_tokens, &entry.state);
        let cr = entry.cache_read_tokens.unwrap_or(0);
        let cw_tok = entry.cache_write_tokens.unwrap_or(0);
        if cr > 0 || cw_tok > 0 {
            let est = if entry.cache_estimated == Some(true) { "~" } else { "" };
            s.push_str(&format!(" ({est}{})", format_tokens(cr + cw_tok)));
        }
        let g = p.layout_no_wrap(s, FontId::proportional(11.5), palette.text_primary);
        p.galley(
            pos2(x + cw - 8.0 - g.size().x, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
        x += cw;
    }

    // 6: 输出 Tokens (right)
    {
        let cw = cols[6];
        let s = token_cell(entry.output_tokens, &entry.state);
        let g = p.layout_no_wrap(s, FontId::proportional(12.0), palette.text_primary);
        p.galley(
            pos2(x + cw - 8.0 - g.size().x, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
        x += cw;
    }

    // 7: 耗时
    {
        let cw = cols[7];
        let dur = entry
            .duration_ms
            .map(|d| format!("{d}ms"))
            .unwrap_or_else(|| "…".to_string());
        let ft = entry
            .first_token_ms
            .map(|f| format!("（首字 {f}ms）"))
            .unwrap_or_default();
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &dur,
            0.0,
            egui::TextFormat {
                font_id: FontId::proportional(12.0),
                color: palette.text_primary,
                ..Default::default()
            },
        );
        if !ft.is_empty() {
            job.append(
                &ft,
                0.0,
                egui::TextFormat {
                    font_id: FontId::proportional(12.0),
                    color: palette.text_muted,
                    ..Default::default()
                },
            );
        }
        let g = p.layout_job(job);
        p.galley(
            pos2(x + 8.0, rect.center().y - g.size().y * 0.5),
            g,
            palette.text_primary,
        );
        x += cw;
    }

    // 8: 积分 (right)
    {
        let cw = cols[8];
        if let Some(c) = entry.credits.filter(|&v| v > 0.0) {
            let s = format_credits(Some(c), true);
            let g = p.layout_no_wrap(
                s,
                FontId::new(12.0, FontFamily::Name("bold".into())),
                palette.primary,
            );
            p.galley(
                pos2(x + cw - 8.0 - g.size().x, rect.center().y - g.size().y * 0.5),
                g,
                palette.primary,
            );
        } else {
            let g = p.layout_no_wrap("-".to_string(), FontId::proportional(12.0), palette.text_muted);
            p.galley(
                pos2(x + cw - 8.0 - g.size().x, rect.center().y - g.size().y * 0.5),
                g,
                palette.text_muted,
            );
        }
    }

    resp
}

fn log_state_tag(state: &str) -> (&'static str, TagColor) {
    match state {
        "pending" => ("排队", TagColor::Default),
        "streaming" => ("输出中", TagColor::Processing),
        "success" => ("成功", TagColor::Success),
        "error" => ("失败", TagColor::Error),
        _ => ("未知", TagColor::Default),
    }
}

fn log_state_badge(state: &str, palette: &ThemePalette) -> (&'static str, Color32) {
    match state {
        "pending" => ("排队", palette.text_muted),
        "streaming" => ("输出中", palette.info),
        "success" => ("成功", palette.success),
        "error" => ("失败", palette.danger),
        _ => ("未知", palette.text_muted),
    }
}

fn protocol_label(proto: &str) -> &str {
    match proto {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "responses" => "Responses",
        "gemini" => "Gemini",
        other => other,
    }
}

fn token_cell(value: Option<u64>, state: &str) -> String {
    match value {
        Some(v) => format_grouped_u64(v),
        None if state == "pending" || state == "streaming" => "…".to_string(),
        None => "-".to_string(),
    }
}

fn format_grouped_u64(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn format_tokens(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.2}亿", n as f64 / 100_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1}万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

fn input_types_label(types: &[String]) -> String {
    if types.is_empty() {
        return "-".to_string();
    }
    types
        .iter()
        .map(|t| match t.as_str() {
            "text" => "文本",
            "image" => "图片",
            "toolResult" => "工具结果",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn output_types_label(types: &[String], state: &str) -> String {
    if !types.is_empty() {
        return types
            .iter()
            .map(|t| match t.as_str() {
                "text" => "文本",
                "thinking" => "推理",
                "toolUse" => "工具调用",
                "webSearch" => "联网搜索",
                other => other,
            })
            .collect::<Vec<_>>()
            .join(" · ");
    }
    if state == "pending" || state == "streaming" {
        "…".to_string()
    } else {
        "-".to_string()
    }
}

fn first_token_segments(entry: &ProxyLogEntry) -> String {
    let (Some(p), Some(u), Some(f)) = (
        entry.prepare_ms,
        entry.upstream_headers_ms,
        entry.first_token_ms,
    ) else {
        return String::new();
    };
    format!(
        "准备账号 {p}ms · 上游接收 {}ms · 模型出字 {}ms",
        (u - p).max(0),
        (f - u).max(0)
    )
}

fn stream_detail_text(entry: &ProxyLogEntry) -> String {
    let mut parts = Vec::new();
    if let Some(ref ev) = entry.stream_events {
        parts.push(format!("文本块 {}", ev.text));
        parts.push(format!("推理块 {}", ev.thinking));
        parts.push(format!("工具调用 {}", ev.tool_calls));
        parts.push(format!("托管搜索 {}", ev.search_calls));
    }
    if let Some(bytes) = entry.request_bytes {
        parts.push(format!("请求体 {}", format_bytes(bytes as u64)));
    }
    parts.join(" · ")
}
