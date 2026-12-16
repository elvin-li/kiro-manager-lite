// 本地反代视图：运行状态、参数配置、12 客户端一键接入、Kiro CLI 环境变量、实时请求日志与按账号用量
use crate::desktop::browser::open_url;
use crate::events::{emit, repaint, toast, AppEvent};
use crate::export::reveal_exported;
use crate::kiro::cli_env::{kiro_cli_env_status, remove_kiro_cli_env, write_kiro_cli_env};
use crate::proxy::clients::install::{
    clear_custom_path, pick_dialog_options, reset_install_cache, save_custom_path,
};
use crate::proxy::clients::{
    apply_proxy_client, open_proxy_client, proxy_client_states, restore_proxy_client,
    ClientApplyInfo,
};
use crate::proxy::{
    apply_proxy_config, clear_proxy_logs, clear_proxy_usage, generate_proxy_key, list_proxy_keys,
    proxy_logs, proxy_models, proxy_status, proxy_usage, refresh_proxy_models, reset_proxy_stats,
    start_proxy, stop_proxy,
};
use crate::runtime::spawn;
use crate::store::{
    get_account_data_arc, get_key_data_arc, get_proxy_config, get_settings, save_proxy_config,
};
use crate::types::{
    group_ids_of_account, group_ids_of_key, is_account_trashed, is_key_trashed, Account,
    KiroCliEnvStatus, KiroModelInfo, ProxyAccountUsage, ProxyClientState, ProxyConfig,
    ProxyLogEntry, ProxyModelCache, ProxyStatus, FALLBACK_MODEL_IDS,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, display_note, endpoint_name, format_bytes,
    format_checked_at, format_credits, format_full_datetime, format_log_time, format_rate,
    mask_email, mask_key,
};
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{ProxyModalRequest, UiAction, UiShared};
use crate::ui::icons::Icon;
use crate::ui::widgets::{
    badge_pill, chip_toggle, danger_btn, modal_window, primary_btn, section_card, section_header,
    side_drawer, stat_tile, status_dot_pill,
};
use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Vec2};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

const LOG_LIMIT: usize = 300;
const PROGRESS_LINE_LIMIT: usize = 200;

const KEEP_ALIVE_MIN_SEC: u64 = 1;
const KEEP_ALIVE_MAX_SEC: u64 = 600;
const HEARTBEAT_MIN_SEC: u64 = 5;
const HEARTBEAT_MAX_SEC: u64 = 120;
const PAYLOAD_LIMIT_MIN_KB: u64 = 256;
const PAYLOAD_LIMIT_MAX_KB: u64 = 204_800;

#[derive(Clone, Copy)]
struct ClientMeta {
    target: &'static str,
    name: &'static str,
    vendor: &'static str,
    site: &'static str,
    restart_hint: &'static str,
    icon_text: &'static str,
    icon_color: Color32,
    is_cli: bool,
}

const CLIENT_METAS: &[ClientMeta] = &[
    ClientMeta {
        target: "claudeCode",
        name: "Claude Code CLI",
        vendor: "Anthropic",
        site: "https://claude.com/product/claude-code",
        restart_hint: "退出当前会话后重新运行 claude 即可生效。",
        icon_text: "CC",
        icon_color: Color32::from_rgb(0xd9, 0x77, 0x57),
        is_cli: true,
    },
    ClientMeta {
        target: "codex",
        name: "Codex CLI",
        vendor: "OpenAI",
        site: "https://developers.openai.com/codex/cli",
        restart_hint: "退出当前 codex 会话后重新启动即可生效。",
        icon_text: "CX",
        icon_color: Color32::from_rgb(0x10, 0xa3, 0x7f),
        is_cli: true,
    },
    ClientMeta {
        target: "deepseek",
        name: "DeepSeek Harness Web",
        vendor: "DeepSeek",
        site: "https://github.com/deepseek-ai/deepseek-harness",
        restart_hint: "退出正在运行的 dsh web 后用下面这条命令重新启动即可生效，或直接点下方按钮打开终端运行。",
        icon_text: "DS",
        icon_color: Color32::from_rgb(0x4d, 0x6b, 0xfe),
        is_cli: true,
    },
    ClientMeta {
        target: "claudeApp",
        name: "Claude Code",
        vendor: "Anthropic",
        site: "https://claude.ai/download",
        restart_hint: "3P 配置只在启动时读取，需要完全退出后重新打开。",
        icon_text: "CL",
        icon_color: Color32::from_rgb(0xd9, 0x77, 0x57),
        is_cli: false,
    },
    ClientMeta {
        target: "codexApp",
        name: "Codex",
        vendor: "OpenAI",
        site: "https://openai.com/codex",
        restart_hint: "配置只在启动时读取，需要完全退出后重新打开。",
        icon_text: "CX",
        icon_color: Color32::from_rgb(0x10, 0xa3, 0x7f),
        is_cli: false,
    },
    ClientMeta {
        target: "deepseekApp",
        name: "DeepSeek Harness",
        vendor: "DeepSeek",
        site: "https://deepseek.com/harness",
        restart_hint: "桌面版会自动热重载这份配置，一般无需重启；没生效再用下面的按钮重启。",
        icon_text: "DS",
        icon_color: Color32::from_rgb(0x4d, 0x6b, 0xfe),
        is_cli: false,
    },
    ClientMeta {
        target: "cursor",
        name: "Cursor",
        vendor: "Anysphere",
        site: "https://cursor.com",
        restart_hint: "配置只在启动时读取，需要完全退出后重新打开。",
        icon_text: "CU",
        icon_color: Color32::from_rgb(0x3b, 0x82, 0xf6),
        is_cli: false,
    },
    ClientMeta {
        target: "vscode",
        name: "VS Code",
        vendor: "Microsoft",
        site: "https://code.visualstudio.com",
        restart_hint: "在 Chat 的模型选择器里选带 Kiro 前缀的模型即可；没出现就重启一下 VS Code。",
        icon_text: "VS",
        icon_color: Color32::from_rgb(0x00, 0x7a, 0xcc),
        is_cli: false,
    },
    ClientMeta {
        target: "workbuddy",
        name: "WorkBuddy",
        vendor: "Tencent",
        site: "https://www.workbuddy.cn",
        restart_hint: "WorkBuddy 会自动重新加载，在模型选择器里选带 Kiro 前缀的模型即可；没出现就重启一下。",
        icon_text: "WB",
        icon_color: Color32::from_rgb(0x07, 0xc1, 0x60),
        is_cli: false,
    },
    ClientMeta {
        target: "qoder",
        name: "Qoder CN",
        vendor: "Alibaba",
        site: "https://qoder.com.cn",
        restart_hint: "重启 Qoder CN 后，在模型选择器里选带 Kiro 前缀的模型即可；需要已登录且账号允许使用自定义模型。",
        icon_text: "QD",
        icon_color: Color32::from_rgb(0xff, 0x6a, 0x00),
        is_cli: false,
    },
    ClientMeta {
        target: "zcode",
        name: "ZCode",
        vendor: "Z.ai",
        site: "https://zcode.z.ai",
        restart_hint: "ZCode 会自动重新加载，在模型选择器的「Kiro Manager Lite」供应商下选模型即可；没出现就重启一下。",
        icon_text: "ZC",
        icon_color: Color32::from_rgb(0x63, 0x66, 0xf1),
        is_cli: false,
    },
    ClientMeta {
        target: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot AI",
        site: "https://www.kimi.com/code",
        restart_hint: "配置只在启动时读取，重启 Kimi Code 后在模型选择器里选带 Kiro 前缀的模型即可。",
        icon_text: "KM",
        icon_color: Color32::from_rgb(0x18, 0x90, 0xff),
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
            Self::PowerShell => "写入 Windows 用户环境变量，PowerShell 与 cmd 都能读到。撤销：把第一行的 Key 换成 $null 再执行",
            Self::Cmd => "写入 Windows 用户环境变量，cmd 与 PowerShell 都能读到。撤销：在「编辑账户的环境变量」里删掉 KIRO_API_KEY",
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
    models: Option<ProxyModelCache>,
    extra_key_count: usize,

    // 风险条 & 展开状态
    risk_open: bool,
    advanced_open: bool,
    cli_env_open: bool,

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
    max_retries_val: u32,
    retry_delay_val: u64,
    keep_alive_val: u64,
    heartbeat_val: u64,
    payload_limit_val: u64,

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

    // 日志搜索/筛选/详情
    log_search: String,
    log_filter: LogStateFilter,
    selected_log_id: Option<u64>,
    expanded_log_ids: HashSet<u64>,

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
            models: None,
            extra_key_count: 0,
            risk_open: true,
            advanced_open: true,
            cli_env_open: false,
            key_revealed: false,
            start_confirm_open: false,
            regen_confirm_open: false,
            listen_open: false,
            listen_allow_lan: false,
            listen_port_buf: "8990".to_string(),
            model_search: String::new(),
            member_search: String::new(),
            max_retries_val: 3,
            retry_delay_val: 500,
            keep_alive_val: 60,
            heartbeat_val: 15,
            payload_limit_val: 153_600,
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
            selected_log_id: None,
            expanded_log_ids: HashSet::new(),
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
                self.sync_numeric_buffers();
                if self.initialized
                    && (self.config.api_key != prev_key || self.config.port != prev_port)
                {
                    self.refresh_extra_key_count();
                    self.trigger_load_clients(false);
                }
            }
            AppEvent::ProxyLogUpdated(maybe_entry) => match maybe_entry {
                None => self.logs.clear(),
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
        ui.add_space(12.0);
        self.render_status_card(ui, shared);
        ui.add_space(12.0);
        self.render_config_card(ui, palette);
        ui.add_space(12.0);
        self.render_clients_card(ui, palette);
        ui.add_space(12.0);
        self.render_kiro_cli_env_card(ui, palette);
        ui.add_space(12.0);
        self.render_logs_card(ui, palette);
        if !self.usage.is_empty() {
            ui.add_space(12.0);
            self.render_usage_card(ui, palette);
        }

        let ctx = ui.ctx().clone();
        self.render_listen_modal(&ctx, palette);
        self.render_start_confirm_modal(&ctx, palette);
        self.render_regen_confirm_modal(&ctx, palette);
        self.render_client_detail_modal(&ctx, palette);
        self.render_client_prompt_modal(&ctx, palette);
        self.render_log_detail_drawer(&ctx, palette);
    }

    fn reload_sync_state(&mut self) {
        self.config = get_proxy_config();
        self.status = proxy_status();
        self.logs = proxy_logs();
        self.usage = proxy_usage();
        self.models = proxy_models();
        self.sync_numeric_buffers();
        self.refresh_extra_key_count();
    }

    fn sync_numeric_buffers(&mut self) {
        self.max_retries_val = self.config.max_retries;
        self.retry_delay_val = self.config.retry_delay_ms;
        self.keep_alive_val = self.config.upstream_keep_alive_sec;
        self.heartbeat_val = self.config.heartbeat_interval_sec;
        self.payload_limit_val = self.config.payload_limit_kb;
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

    // ============ 1. 风险提示 ============

    fn render_risk_banner(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let bg = Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 20);
        let stroke = Color32::from_rgba_unmultiplied(palette.danger.r(), palette.danger.g(), palette.danger.b(), 95);
        Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("⚠ 反代有风险，使用需谨慎")
                            .strong()
                            .size(13.5)
                            .color(palette.danger),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let toggle_lbl = if self.risk_open { "收起 ▲" } else { "展开 ▼" };
                        if ui
                            .add(egui::Button::new(RichText::new(toggle_lbl).size(12.0).color(palette.primary)).frame(false))
                            .clicked()
                        {
                            self.risk_open = !self.risk_open;
                        }
                    });
                });
                if self.risk_open {
                    ui.add_space(6.0);
                    let items = [
                        ("1、账号风险：", "反代把 Kiro 的内部对话接口包装成 Anthropic / OpenAI 协议给第三方客户端用，属于非官方用法，可能违反服务条款。请求量、并发、模型全由客户端决定，异常流量容易触发风控，账号有被限流甚至封禁的可能，账号池里的其他账号也会被连带牵扯。"),
                        ("2、额度风险：", "调用消耗的是你自己账号的积分。agent 类客户端会自动多轮调用、反复读写文件与联网搜索，一次任务就可能烧掉大量额度。"),
                        ("3、暴露风险：", "服务默认只监听本机。关掉 API Key 校验后本机任何程序都能白用你的额度；把监听地址改成 0.0.0.0 后，同一网络下的任意设备都能直接调用，务必保持校验开启。"),
                        ("4、数据风险：", "客户端发出的全部内容（源码、配置、密钥等敏感信息）都会原样转发给上游，请求元信息（模型、账号、token 数、内容类型）会留在本地日志里。"),
                        ("5、配置风险：", "一键接入会改写客户端的本地配置文件。本应用会先完整备份、支持一键还原，但仍建议你自己也留一份。"),
                    ];
                    for (title, body) in items {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            ui.label(RichText::new(title).size(12.0).strong());
                            ui.label(RichText::new(body).size(12.0).color(palette.text_primary));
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
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        section_header(ui, palette, Icon::Globe, palette.primary, "本地反代", "");
                        if self.status.running {
                            status_dot_pill(ui, "运行中", palette.success);
                        } else {
                            status_dot_pill(ui, "未启动", palette.text_muted);
                        }
                        if active_conns > 0 {
                            badge_pill(ui, &format!("活跃连接 {active_conns}"), palette.info);
                        }
                        if let Some(started) = self.status.started_at.filter(|_| self.status.running) {
                            ui.label(
                                RichText::new(format!("启动于 {}", format_checked_at(Some(started))))
                                    .size(11.5)
                                    .color(palette.text_muted),
                            );
                        }
                        if let Some(ref err) = self.status.error {
                            badge_pill(ui, err, palette.danger);
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "把账号池转成 OpenAI / Anthropic / Gemini 兼容的模型接口，自动选号与失败换号、托管联网搜索，流式、工具调用、图片与推理完整转换，Claude Code、Codex、Cursor 等客户端可一键接入。",
                        )
                        .size(12.5)
                        .color(palette.text_muted),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.status.running {
                        let btn = danger_btn(
                            if self.server_busy { "停止中…" } else { "关闭反代" },
                            palette,
                        );
                        if ui.add_enabled(!self.server_busy, btn).clicked() {
                            self.stop_proxy_now();
                        }
                    } else {
                        let btn = primary_btn(
                            if self.server_busy { "启动中…" } else { "启动反代" },
                            palette,
                        );
                        if ui.add_enabled(!self.server_busy, btn).clicked() {
                            self.start_confirm_open = true;
                        }
                    }
                });
            });

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            ui.columns(2, |cols| {
                // 左列：本地反代 URL
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(&mut cols[0], |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("本地反代 URL").size(12.0).color(palette.text_muted));
                            if self.config.allow_lan {
                                badge_pill(ui, "局域网可访问", palette.warning);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(egui::Button::new(RichText::new("修改地址").size(12.0).color(palette.primary)).frame(false))
                                    .clicked()
                                {
                                    self.listen_allow_lan = self.config.allow_lan;
                                    self.listen_port_buf = self.config.port.to_string();
                                    self.listen_open = true;
                                }
                                if ui
                                    .add(egui::Button::new(RichText::new("API 端点").size(12.0).color(palette.primary)).frame(false))
                                    .clicked()
                                {
                                    shared.push(UiAction::OpenProxyModal(ProxyModalRequest::Endpoints));
                                }
                            });
                        });
                        ui.add_space(6.0);
                        let base = self.base_url();
                        let openai = self.openai_base_url();
                        for (lbl, url) in [
                            ("Anthropic 客户端 URL：", base),
                            ("OpenAI 客户端 URL：", openai),
                        ] {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(lbl).size(12.0).color(palette.text_muted));
                                ui.label(RichText::new(&url).monospace().strong().size(12.0));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(egui::Button::new(RichText::new("复制").size(11.5).color(palette.primary)).frame(false))
                                        .clicked()
                                    {
                                        match copy_to_clipboard(&url) {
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
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(&mut cols[1], |ui| {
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
                                if ui
                                    .add(egui::Button::new(RichText::new("管理 Key").size(12.0).color(palette.primary)).frame(false))
                                    .clicked()
                                {
                                    shared.push(UiAction::OpenProxyModal(ProxyModalRequest::Keys));
                                }
                                let regen_lbl = if self.regenerating { "生成中…" } else { "重新生成" };
                                if ui
                                    .add_enabled(
                                        !self.regenerating,
                                        egui::Button::new(RichText::new(regen_lbl).size(12.0).color(palette.primary)).frame(false),
                                    )
                                    .clicked()
                                {
                                    if self.config.api_key.is_empty() {
                                        self.do_regenerate_default_key();
                                    } else {
                                        self.regen_confirm_open = true;
                                    }
                                }
                                let rev_lbl = if self.key_revealed { "隐藏" } else { "显示" };
                                if ui
                                    .add_enabled(
                                        !self.config.api_key.is_empty(),
                                        egui::Button::new(RichText::new(rev_lbl).size(12.0).color(palette.primary)).frame(false),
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
                            ui.horizontal(|ui| {
                                let resp = ui.add(
                                    egui::Button::new(
                                        RichText::new(shown).monospace().strong().size(13.0),
                                    )
                                    .frame(false),
                                );
                                if resp
                                    .on_hover_text("点击复制完整 API Key")
                                    .clicked()
                                {
                                    match copy_to_clipboard(&self.config.api_key) {
                                        Ok(()) => toast("success", "API Key 已复制"),
                                        Err(e) => toast("error", e),
                                    }
                                }
                            });
                        }
                    });
            });
        });
    }

    // ============ 3. 参数配置卡 ============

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

        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("参数").size(15.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let adv_lbl = if self.advanced_open {
                        "收起网络与高级参数 ▲"
                    } else {
                        "展开网络与高级参数 ▼"
                    };
                    if ui
                        .add(egui::Button::new(RichText::new(adv_lbl).size(12.0).color(palette.primary)).frame(false))
                        .clicked()
                    {
                        self.advanced_open = !self.advanced_open;
                    }
                });
            });
            ui.add_space(8.0);

            // 账号来源
            let is_key_source = self.config.account_source == "apiKey";
            let source_noun = if is_key_source { "API Key" } else { "账号" };
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("账号来源：").strong().size(13.0));
                if chip_toggle(ui, palette, "账户", !is_key_source).clicked() && is_key_source {
                    self.change_pool(json!({ "accountSource": "account" }));
                }
                if chip_toggle(ui, palette, "API Key", is_key_source).clicked() && !is_key_source {
                    self.change_pool(json!({ "accountSource": "apiKey" }));
                }
                ui.label(
                    RichText::new(if is_key_source {
                        "从「API Key」里取 Kiro API Key（ksk_）发请求"
                    } else {
                        "从「账号管理」里取账号发请求"
                    })
                    .size(12.0)
                    .color(palette.text_muted),
                );
            });

            ui.add_space(6.0);

            // 使用策略
            let mode = self.config.account_mode.clone();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("使用策略：").strong().size(13.0));
                if chip_toggle(ui, palette, "轮询", mode == "roundRobin").clicked()
                    && mode != "roundRobin"
                {
                    self.change_pool(json!({ "accountMode": "roundRobin" }));
                }
                if chip_toggle(ui, palette, "指定分组", mode == "group").clicked()
                    && mode != "group"
                {
                    self.change_pool(json!({ "accountMode": "group" }));
                }
                let sel_lbl = format!("指定{source_noun}");
                if chip_toggle(ui, palette, &sel_lbl, mode == "selected").clicked()
                    && mode != "selected"
                {
                    self.change_pool(json!({ "accountMode": "selected" }));
                }
            });

            if mode == "group" {
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        if is_key_source {
                            let kd = get_key_data_arc();
                            let groups = kd.groups.as_deref().unwrap_or(&[]);
                            if groups.is_empty() {
                                ui.label(RichText::new("还没有 API Key 分组").size(12.0).color(palette.text_muted));
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    for g in groups {
                                        let cnt = kd
                                            .keys
                                            .iter()
                                            .filter(|k| {
                                                !is_key_trashed(k)
                                                    && group_ids_of_key(k).contains(&g.id)
                                            })
                                            .count();
                                        let selected = self.config.key_group_ids.contains(&g.id);
                                        if chip_toggle(ui, palette, &format!("{}（{cnt}）", g.name), selected).clicked() {
                                            let mut next = self.config.key_group_ids.clone();
                                            if selected {
                                                next.retain(|id| id != &g.id);
                                            } else {
                                                next.push(g.id.clone());
                                            }
                                            self.change_pool(json!({ "keyGroupIds": next }));
                                        }
                                    }
                                });
                            }
                        } else {
                            let ad = get_account_data_arc();
                            let groups = ad.groups.as_deref().unwrap_or(&[]);
                            if groups.is_empty() {
                                ui.label(RichText::new("还没有账号分组").size(12.0).color(palette.text_muted));
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    for g in groups {
                                        let cnt = ad
                                            .accounts
                                            .iter()
                                            .filter(|a| {
                                                !is_account_trashed(a)
                                                    && group_ids_of_account(a).contains(&g.id)
                                            })
                                            .count();
                                        let selected = self.config.group_ids.contains(&g.id);
                                        if chip_toggle(ui, palette, &format!("{}（{cnt}）", g.name), selected).clicked() {
                                            let mut next = self.config.group_ids.clone();
                                            if selected {
                                                next.retain(|id| id != &g.id);
                                            } else {
                                                next.push(g.id.clone());
                                            }
                                            self.change_pool(json!({ "groupIds": next }));
                                        }
                                    }
                                });
                            }
                        }
                    });
            } else if mode == "selected" {
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("筛选{source_noun}：")).size(12.0).color(palette.text_muted));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.member_search)
                                    .desired_width(220.0)
                                    .hint_text("输入邮箱 / 备注 / Key 搜索…"),
                            );
                        });
                        ui.add_space(4.0);
                        let needle = self.member_search.trim().to_lowercase();
                        egui::ScrollArea::vertical()
                            .id_salt(egui::Id::NULL.with("proxy_pool_member_scroll"))
                            .max_height(130.0)
                            .show(ui, |ui| {
                                if is_key_source {
                                    let kd = get_key_data_arc();
                                    let mut any = false;
                                    for k in kd.keys.iter().filter(|k| !is_key_trashed(k)) {
                                        let key_disp = display_key(&k.key, mask_key_val);
                                        let lbl = if let Some(ref em) = k.email.as_deref().filter(|s| !s.is_empty()) {
                                            format!("{} · {key_disp}", display_email(em, mask_key_email))
                                        } else {
                                            let note = display_note(k.note.as_deref(), mask_key_note);
                                            if note.is_empty() {
                                                key_disp
                                            } else {
                                                format!("{note} · {key_disp}")
                                            }
                                        };
                                        if !needle.is_empty() && !lbl.to_lowercase().contains(&needle) {
                                            continue;
                                        }
                                        any = true;
                                        let mut checked = self.config.key_ids.contains(&k.id);
                                        if ui.checkbox(&mut checked, lbl).changed() {
                                            let mut next = self.config.key_ids.clone();
                                            if checked {
                                                if !next.contains(&k.id) {
                                                    next.push(k.id.clone());
                                                }
                                            } else {
                                                next.retain(|id| id != &k.id);
                                            }
                                            self.change_pool(json!({ "keyIds": next }));
                                        }
                                    }
                                    if !any {
                                        ui.label(RichText::new("没有匹配的 API Key").size(12.0).color(palette.text_muted));
                                    }
                                } else {
                                    let ad = get_account_data_arc();
                                    let mut any = false;
                                    for a in ad.accounts.iter().filter(|a| !is_account_trashed(a)) {
                                        let mut lbl = display_email(&a.email, mask_acc_email);
                                        if let Some(ref nick) = a.nickname.as_deref().filter(|s| !s.is_empty()) {
                                            if !mask_acc_nick {
                                                lbl = format!("{lbl} · {nick}");
                                            }
                                        }
                                        if a.status == "banned" {
                                            lbl.push_str(" [已封禁]");
                                        }
                                        if !needle.is_empty() && !lbl.to_lowercase().contains(&needle) {
                                            continue;
                                        }
                                        any = true;
                                        let mut checked = self.config.account_ids.contains(&a.id);
                                        ui.add_enabled_ui(a.status != "banned", |ui| {
                                            if ui.checkbox(&mut checked, lbl).changed() {
                                                let mut next = self.config.account_ids.clone();
                                                if checked {
                                                    if !next.contains(&a.id) {
                                                        next.push(a.id.clone());
                                                    }
                                                } else {
                                                    next.retain(|id| id != &a.id);
                                                }
                                                self.change_pool(json!({ "accountIds": next }));
                                            }
                                        });
                                    }
                                    if !any {
                                        ui.label(RichText::new("没有匹配的账号").size(12.0).color(palette.text_muted));
                                    }
                                }
                            });
                    });
            }

            let scope_count = self.scope_ids().len();
            ui.label(
                RichText::new(format!(
                    "当前参与轮询 {scope_count} 个{source_noun}，请求依次分给它们；{}",
                    if is_key_source {
                        "额度用尽的 Key 会排到最后"
                    } else {
                        "封禁与凭证失效的账号会自动跳过"
                    }
                ))
                .size(11.5)
                .color(palette.text_muted),
            );

            ui.add_space(8.0);

            // 模型与推理档位 + 刷新模型
            let models = self.available_models();
            let current_model_info = models
                .iter()
                .find(|m| m.model_id == self.config.default_model)
                .cloned();
            let current_model_label = current_model_info
                .as_ref()
                .map(Self::model_label)
                .unwrap_or_else(|| self.config.default_model.clone());

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("模型：").strong().size(13.0));
                egui::ComboBox::from_id_salt(egui::Id::NULL.with("proxy_default_model_combo"))
                    .selected_text(&current_model_label)
                    .width(280.0)
                    .show_ui(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.model_search)
                                .desired_width(240.0)
                                .hint_text("搜索模型…"),
                        );
                        ui.separator();
                        let q = self.model_search.trim().to_lowercase();
                        for m in &models {
                            let label = Self::model_label(m);
                            if !q.is_empty()
                                && !label.to_lowercase().contains(&q)
                                && !m.model_id.to_lowercase().contains(&q)
                            {
                                continue;
                            }
                            let selected = m.model_id == self.config.default_model;
                            if ui.selectable_label(selected, &label).clicked() && !selected {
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
                            }
                        }
                    });

                // 推理档位选择
                if let Some(effort) = current_model_info.as_ref().and_then(|m| m.effort.as_ref()) {
                    if !effort.options.is_empty() {
                        ui.label(RichText::new("推理档位：").size(12.5).color(palette.text_muted));
                        let eff_label = if self.config.default_effort.is_empty() {
                            match effort.default.as_deref() {
                                Some(d) => format!("上游默认（{d}）"),
                                None => "上游默认".to_string(),
                            }
                        } else if effort.default.as_deref() == Some(self.config.default_effort.as_str()) {
                            format!("{}（默认）", self.config.default_effort)
                        } else {
                            self.config.default_effort.clone()
                        };
                        egui::ComboBox::from_id_salt(egui::Id::NULL.with("proxy_default_effort_combo"))
                            .selected_text(eff_label)
                            .width(140.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(self.config.default_effort.is_empty(), "上游默认（不传）")
                                    .clicked()
                                    && !self.config.default_effort.is_empty()
                                {
                                    self.patch_config(json!({ "defaultEffort": "" }), true);
                                }
                                for opt in &effort.options {
                                    let lbl = if effort.default.as_deref() == Some(opt.as_str()) {
                                        format!("{opt}（默认）")
                                    } else {
                                        opt.clone()
                                    };
                                    if ui
                                        .selectable_label(self.config.default_effort == *opt, lbl)
                                        .clicked()
                                        && self.config.default_effort != *opt
                                    {
                                        self.patch_config(json!({ "defaultEffort": opt }), true);
                                    }
                                }
                            });
                    }
                }

                let refresh_lbl = if self.models_loading {
                    "刷新中…"
                } else {
                    "⟳ 刷新模型"
                };
                if ui
                    .add_enabled(!self.models_loading, egui::Button::new(refresh_lbl))
                    .on_hover_text("用当前选中的账号重新拉取模型列表")
                    .clicked()
                {
                    self.trigger_refresh_models(false);
                }
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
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
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                    let copy_btn = ui.add(
                        egui::Button::new(RichText::new(masked_owner).size(11.5).color(palette.primary))
                            .frame(false),
                    );
                    if copy_btn
                        .on_hover_text(if is_mail { "点击复制完整邮箱" } else { "点击复制" })
                        .clicked()
                    {
                        let _ = copy_to_clipboard(owner);
                        toast("success", if is_mail { "邮箱已复制" } else { "已复制" });
                    }
                    ui.label(
                        RichText::new(format!(
                            "· {}。客户端点名的模型在列表里就直接用；带日期或短横的写法会自动匹配，认不出的回落到上面选的模型。",
                            format_checked_at(Some(cache.fetched_at))
                        ))
                        .size(11.5)
                        .color(palette.text_muted),
                    );
                } else {
                    ui.label(
                        RichText::new("模型列表：还没有从账号拉取过，暂用内置常用模型。客户端点名的模型在列表里就直接用，认不出的回落到上面选的模型。")
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                }
            });

            if let Some(effort) = current_model_info.as_ref().and_then(|m| m.effort.as_ref()) {
                if !effort.options.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "推理档位：该模型可选 {}，默认 {}；客户端自己点名档位时以客户端为准，不支持时就近取值。",
                            effort.options.join(" / "),
                            effort.default.as_deref().unwrap_or("未标注")
                        ))
                        .size(11.5)
                        .color(palette.text_muted),
                    );
                }
            }

            ui.add_space(8.0);

            // 上游端点
            let ep = self.config.endpoint.clone();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("上游端点：").strong().size(13.0));
                for (val, lbl) in [
                    ("auto", "自动"),
                    ("amazonq", "Amazon Q"),
                    ("codewhisperer", "CodeWhisperer"),
                ] {
                    if chip_toggle(ui, palette, lbl, ep == val).clicked() && ep != val {
                        self.patch_config(json!({ "endpoint": val }), false);
                    }
                }
                ui.label(
                    RichText::new("推荐自动 = 先 Amazon Q，失败再试 CodeWhisperer（与 Kiro IDE 一致）")
                        .size(11.5)
                        .color(palette.text_muted),
                );
            });

            if self.advanced_open {
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                // 自动重试
                let mut retry_on = self.config.retry_enabled;
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("自动重试：").strong().size(13.0));
                    if ui
                        .checkbox(&mut retry_on, "失败自动重试")
                        .on_hover_text("开启后先在同一个号上按间隔重试，仍失败再换下一个号")
                        .changed()
                    {
                        self.patch_config(json!({ "retryEnabled": retry_on }), false);
                    }
                    if self.config.retry_enabled {
                        ui.label(RichText::new("每号重试").size(12.0).color(palette.text_muted));
                        let r1 = ui.add(
                            egui::DragValue::new(&mut self.max_retries_val)
                                .range(0..=10)
                                .speed(0.2)
                                .suffix(" 次"),
                        );
                        if r1.changed() || r1.lost_focus() {
                            let val = self.max_retries_val.min(10);
                            if val != self.config.max_retries {
                                self.patch_config(json!({ "maxRetries": val }), false);
                            }
                        }
                        ui.label(RichText::new("间隔").size(12.0).color(palette.text_muted));
                        let r2 = ui.add(
                            egui::DragValue::new(&mut self.retry_delay_val)
                                .range(0..=10_000)
                                .speed(50.0)
                                .suffix(" ms"),
                        );
                        if r2.changed() || r2.lost_focus() {
                            let val = self.retry_delay_val.min(10_000);
                            if val != self.config.retry_delay_ms {
                                self.patch_config(json!({ "retryDelayMs": val }), false);
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                // 连接保持 + 心跳保活
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("连接保持：").strong().size(13.0));
                    ui.label(RichText::new("上游连接空闲").size(12.0).color(palette.text_muted));
                    let r_ka = ui.add(
                        egui::DragValue::new(&mut self.keep_alive_val)
                            .range(KEEP_ALIVE_MIN_SEC..=KEEP_ALIVE_MAX_SEC)
                            .speed(1.0)
                            .suffix(" 秒后断开"),
                    );
                    if r_ka.changed() || r_ka.lost_focus() {
                        let val = self
                            .keep_alive_val
                            .clamp(KEEP_ALIVE_MIN_SEC, KEEP_ALIVE_MAX_SEC);
                        if val != self.config.upstream_keep_alive_sec {
                            self.patch_config(json!({ "upstreamKeepAliveSec": val }), false);
                        }
                    }

                    ui.add_space(16.0);

                    ui.label(RichText::new("心跳保活：").strong().size(13.0));
                    let mut hb_on = self.config.heartbeat_enabled;
                    if ui
                        .checkbox(&mut hb_on, "流式心跳")
                        .on_hover_text("流式回复开始后长时间无输出时补发 ping / SSE 注释防止客户端断开")
                        .changed()
                    {
                        self.patch_config(json!({ "heartbeatEnabled": hb_on }), false);
                    }
                    if self.config.heartbeat_enabled {
                        ui.label(RichText::new("静默超过").size(12.0).color(palette.text_muted));
                        let r_hb = ui.add(
                            egui::DragValue::new(&mut self.heartbeat_val)
                                .range(HEARTBEAT_MIN_SEC..=HEARTBEAT_MAX_SEC)
                                .speed(1.0)
                                .suffix(" 秒发一次"),
                        );
                        if r_hb.changed() || r_hb.lost_focus() {
                            let val = self
                                .heartbeat_val
                                .clamp(HEARTBEAT_MIN_SEC, HEARTBEAT_MAX_SEC);
                            if val != self.config.heartbeat_interval_sec {
                                self.patch_config(json!({ "heartbeatIntervalSec": val }), false);
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                // 工具 & 日志
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("工具：").strong().size(13.0));
                    let mut managed_tools = self.config.managed_tool_execution;
                    ui.add_enabled_ui(!self.config.disable_tools, |ui| {
                        if ui
                            .checkbox(&mut managed_tools, "工具执行模式（托管联网搜索）")
                            .on_hover_text("开启时为模型注入并托管执行联网搜索；关闭时不注入也不代执行工具")
                            .changed()
                        {
                            self.patch_config(json!({ "managedToolExecution": managed_tools }), false);
                        }
                    });
                    let mut disable_tools = self.config.disable_tools;
                    if ui
                        .checkbox(&mut disable_tools, "禁用工具调用")
                        .on_hover_text("开启后剥离请求里的全部工具定义，适合纯文本对话")
                        .changed()
                    {
                        self.patch_config(json!({ "disableTools": disable_tools }), false);
                    }
                    if self.config.disable_tools {
                        ui.label(
                            RichText::new("已禁用工具：agent 将无法读写文件或执行命令")
                                .size(11.5)
                                .color(palette.warning),
                        );
                    }
                });

                ui.add_space(4.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("日志：").strong().size(13.0));
                    let mut log_req = self.config.log_requests;
                    if ui.checkbox(&mut log_req, "记录请求日志").changed() {
                        self.patch_config(json!({ "logRequests": log_req }), false);
                    }
                    let mut log_stream = self.config.log_stream_events;
                    if ui
                        .checkbox(&mut log_stream, "流式事件摘要写入应用日志")
                        .changed()
                    {
                        self.patch_config(json!({ "logStreamEvents": log_stream }), false);
                    }
                });

                ui.add_space(4.0);

                // 载荷上限 + 其它
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("载荷上限：").strong().size(13.0));
                    let r_pl = ui.add(
                        egui::DragValue::new(&mut self.payload_limit_val)
                            .range(PAYLOAD_LIMIT_MIN_KB..=PAYLOAD_LIMIT_MAX_KB)
                            .speed(128.0)
                            .suffix(" KB"),
                    );
                    if r_pl.changed() || r_pl.lost_focus() {
                        let val = self
                            .payload_limit_val
                            .clamp(PAYLOAD_LIMIT_MIN_KB, PAYLOAD_LIMIT_MAX_KB);
                        if val != self.config.payload_limit_kb {
                            self.patch_config(json!({ "payloadLimitKb": val }), false);
                        }
                    }
                    ui.label(
                        RichText::new("默认 153600 (150MB)，遇到上游报 400 过大可调小如 900")
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                });

                ui.add_space(4.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("其它：").strong().size(13.0));
                    let mut auto_start = self.config.auto_start;
                    if ui.checkbox(&mut auto_start, "应用启动时自动启动反代").changed() {
                        self.patch_config(json!({ "autoStart": auto_start }), false);
                    }
                    let mut require_key = self.config.require_api_key;
                    if ui.checkbox(&mut require_key, "强制校验 API Key").changed() {
                        self.patch_config(json!({ "requireApiKey": require_key }), false);
                    }
                    if !self.config.require_api_key {
                        ui.label(
                            RichText::new("⚠ 关掉校验等于本机任何程序都能白用你的账号额度")
                                .size(11.5)
                                .color(palette.warning),
                        );
                    }
                });
            }
        });
    }

    // ============ 4. 12 客户端接入 ============

    fn render_clients_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("一键接入桌面 agent").size(15.0).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = if self.clients_loading {
                        "检测中…"
                    } else {
                        "⟳ 重新检测"
                    };
                    if ui
                        .add_enabled(!self.clients_loading, egui::Button::new(lbl))
                        .clicked()
                    {
                        self.trigger_load_clients(true);
                    }
                });
            });
            ui.add_space(8.0);

            let groups: [(&str, &str, &[&str]); 2] = [
                ("命令行 Agent", "终端运行", &["claudeCode", "codex", "deepseek"]),
                (
                    "桌面应用",
                    "可视化图形界面客户端",
                    &[
                        "claudeApp",
                        "codexApp",
                        "deepseekApp",
                        "cursor",
                        "vscode",
                        "workbuddy",
                        "qoder",
                        "zcode",
                        "kimi",
                    ],
                ),
            ];

            for (g_title, g_hint, targets) in groups {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(g_title).strong().size(13.0));
                    ui.label(RichText::new(g_hint).size(11.5).color(palette.text_muted));
                });
                ui.add_space(6.0);

                let cols_n = 3usize;
                for row_chunk in targets.chunks(cols_n) {
                    ui.columns(cols_n, |cols| {
                        for (idx, &target) in row_chunk.iter().enumerate() {
                            let meta = client_meta(target);
                            let state = self.clients.iter().find(|c| c.target == target).cloned();
                            let installed = state.as_ref().map(|s| s.installed).unwrap_or(false);
                            let applied = state.as_ref().map(|s| s.applied).unwrap_or(false);

                            let fill = if applied {
                                palette.primary_soft
                            } else {
                                palette.bg_block
                            };
                            let border = if applied {
                                Stroke::new(1.0, palette.primary)
                            } else {
                                Stroke::new(1.0, palette.border)
                            };
                            let resp = Frame::new()
                                .fill(fill)
                                .stroke(border)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(10))
                                .show(&mut cols[idx], |ui| {
                                    ui.set_min_height(52.0);
                                    ui.horizontal(|ui| {
                                        Self::draw_client_icon(ui, meta, 32.0);
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(meta.name).strong().size(13.0));
                                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                    if !installed {
                                                        badge_pill(ui, "未安装", palette.text_muted);
                                                    } else if applied {
                                                        badge_pill(ui, "已接入", palette.success);
                                                    } else {
                                                        badge_pill(ui, "未配置", palette.text_muted);
                                                    }
                                                });
                                            });
                                            ui.label(
                                                RichText::new(format!("提供商：{}", meta.vendor))
                                                    .size(11.5)
                                                    .color(palette.text_muted),
                                            );
                                        });
                                    });
                                });
                            if resp.response.interact(egui::Sense::click()).clicked() {
                                self.client_detail_target = Some(target.to_string());
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                ui.add_space(4.0);
            }

            ui.label(
                RichText::new(format!(
                    "点卡片查看配置文件位置与写入 / 还原操作。其它 OpenAI 兼容客户端（Cherry Studio、Cline、Continue 等）手动填 {} 与 API Key 即可。",
                    self.openai_base_url()
                ))
                .size(11.5)
                .color(palette.text_muted),
            );
        });
    }

    fn draw_client_icon(ui: &mut egui::Ui, meta: &ClientMeta, size: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
        let painter = ui.painter();
        let bg = Color32::from_rgba_unmultiplied(
            meta.icon_color.r(),
            meta.icon_color.g(),
            meta.icon_color.b(),
            34,
        );
        let stroke = Color32::from_rgba_unmultiplied(
            meta.icon_color.r(),
            meta.icon_color.g(),
            meta.icon_color.b(),
            120,
        );
        painter.rect(
            rect,
            CornerRadius::same(9),
            bg,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let font = egui::FontId::proportional((size * 0.40).max(11.0));
        let galley = painter.layout_no_wrap(meta.icon_text.to_string(), font, meta.icon_color);
        painter.galley(
            egui::pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            meta.icon_color,
        );
    }

    // ============ 5. Kiro CLI 环境变量管理 ============

    fn render_kiro_cli_env_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Kiro CLI 环境变量（KIRO_API_KEY）").size(15.0).strong());
                if let Some(ref st) = self.kiro_cli_env {
                    if st.value.is_some() {
                        badge_pill(ui, "已配置", palette.success);
                    } else {
                        badge_pill(ui, "未配置", palette.text_muted);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let toggle_lbl = if self.cli_env_open { "收起 ▲" } else { "展开 ▼" };
                    if ui
                        .add(egui::Button::new(RichText::new(toggle_lbl).size(12.0).color(palette.primary)).frame(false))
                        .clicked()
                    {
                        self.cli_env_open = !self.cli_env_open;
                    }
                    if ui
                        .add_enabled(
                            !self.kiro_cli_busy,
                            egui::Button::new(RichText::new("⟳ 刷新").size(12.0).color(palette.primary)).frame(false),
                        )
                        .clicked()
                    {
                        self.trigger_load_cli_env();
                    }
                });
            });

            if !self.cli_env_open {
                ui.label(
                    RichText::new("管理终端环境变量 KIRO_API_KEY（用于 kiro-cli 非交互模式，新开终端自动生效）")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                return;
            }

            ui.add_space(6.0);
            ui.label(
                RichText::new("Kiro CLI 读取环境变量 KIRO_API_KEY 登录，不用浏览器，适合 CI/CD 与自动化脚本。")
                    .size(12.0)
                    .color(palette.text_muted),
            );
            ui.add_space(6.0);

            if let Some(ref st) = self.kiro_cli_env {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("当前状态：").strong().size(12.5));
                    if let Some(ref val) = st.value {
                        let shown = if self.kiro_cli_key_revealed {
                            val.clone()
                        } else {
                            mask_key(val)
                        };
                        ui.label(RichText::new(shown).monospace().size(12.5).color(palette.success));
                        if ui
                            .small_button(if self.kiro_cli_key_revealed { "隐藏" } else { "显示" })
                            .clicked()
                        {
                            self.kiro_cli_key_revealed = !self.kiro_cli_key_revealed;
                        }
                        if ui.small_button("复制").clicked() {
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
                            ui.label(RichText::new(loc).monospace().size(11.5).color(palette.text_muted));
                            if Path::new(loc).exists() && ui.small_button("定位").clicked() {
                                reveal_exported(Path::new(loc));
                            }
                        });
                    }
                }
            }

            ui.add_space(6.0);
            let gateway_keys = get_key_data_arc();
            let live_keys: Vec<_> = gateway_keys
                .keys
                .iter()
                .filter(|k| !is_key_trashed(k))
                .collect();

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("写入 Key：").strong().size(12.5));
                ui.add(
                    egui::TextEdit::singleline(&mut self.kiro_cli_key_input)
                        .desired_width(280.0)
                        .password(!self.kiro_cli_key_revealed)
                        .hint_text("输入或从网关选择 ksk_..."),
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
                                if ui.selectable_label(self.kiro_cli_key_input == k.key, label).clicked() {
                                    self.kiro_cli_key_input = k.key.clone();
                                }
                            }
                        });
                }
                let can_write = !self.kiro_cli_busy && !self.kiro_cli_key_input.trim().is_empty();
                if ui
                    .add_enabled(can_write, egui::Button::new("一键写入"))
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
                let can_remove = !self.kiro_cli_busy
                    && self.kiro_cli_env.as_ref().is_some_and(|s| s.managed);
                if ui
                    .add_enabled(can_remove, egui::Button::new("移除"))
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

            ui.add_space(6.0);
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
                if ui.small_button("复制命令").clicked() {
                    let key_for_cmd = if !self.kiro_cli_key_input.trim().is_empty() {
                        self.kiro_cli_key_input.trim().to_string()
                    } else if let Some(v) = self.kiro_cli_env.as_ref().and_then(|s| s.value.clone()) {
                        v
                    } else {
                        "YOUR_KIRO_API_KEY".to_string()
                    };
                    let _ = copy_to_clipboard(&self.kiro_cli_shell.command(&key_for_cmd));
                    toast("success", "命令已复制");
                }
            });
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
                    .map(|v| if self.kiro_cli_key_revealed { v.to_string() } else { mask_key(v) })
                    .unwrap_or_else(|| "YOUR_KIRO_API_KEY".to_string())
            };
            Frame::new()
                .fill(palette.bg_code)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.label(RichText::new(self.kiro_cli_shell.command(&preview_key)).monospace().size(11.5));
                });
            ui.label(
                RichText::new(self.kiro_cli_shell.hint())
                    .size(11.0)
                    .color(palette.text_muted),
            );
        });
    }

    // ============ 6. 请求日志与统计 ============

    fn render_logs_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");

        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("请求日志（{} 条，实时更新）", self.logs.len()))
                        .size(15.0)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("清零统计").clicked() {
                        self.status = reset_proxy_stats();
                        clear_proxy_usage();
                        self.usage.clear();
                        toast("success", "统计已清零");
                    }
                    if ui
                        .add_enabled(!self.logs.is_empty(), egui::Button::new("清空日志"))
                        .clicked()
                    {
                        clear_proxy_logs();
                        self.logs.clear();
                        self.selected_log_id = None;
                        self.expanded_log_ids.clear();
                    }
                    if ui.button("⟳ 刷新").clicked() {
                        self.reload_sync_state();
                    }
                });
            });

            ui.add_space(10.0);

            // 6 格统计条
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
            ui.columns(6, |cols| {
                stat_tile(&mut cols[0], palette, "请求", &self.status.requests.to_string(), "", palette.text_primary);
                stat_tile(&mut cols[1], palette, "成功", &self.status.succeeded.to_string(), "", palette.success);
                stat_tile(&mut cols[2], palette, "失败", &self.status.failed.to_string(), "", palette.danger);
                stat_tile(&mut cols[3], palette, "成功率", &format!("{rate:.1}%"), "", rate_color);
                stat_tile(&mut cols[4], palette, "消耗 Tokens", &format_tokens(total_tokens), "", palette.info);
                stat_tile(
                    &mut cols[5],
                    palette,
                    "消耗积分",
                    &format_credits(Some(self.status.credits), true),
                    "",
                    palette.primary,
                );
            });

            ui.add_space(10.0);

            // 搜索 & 状态筛选
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.log_search)
                        .desired_width(260.0)
                        .hint_text("搜索模型 / 路径 / 账号 / Key / 错误…"),
                );
                for (flt, lbl) in [
                    (LogStateFilter::All, "全部"),
                    (LogStateFilter::Active, "进行中"),
                    (LogStateFilter::Success, "成功"),
                    (LogStateFilter::Error, "失败"),
                ] {
                    if chip_toggle(ui, palette, lbl, self.log_filter == flt).clicked() {
                        self.log_filter = flt;
                    }
                }
            });

            ui.add_space(8.0);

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
                        || e.error
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&needle)
                })
                .cloned()
                .collect();

            if filtered.is_empty() {
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                RichText::new(if self.logs.is_empty() {
                                    "还没有请求。启动反代并在客户端里发一条消息就能看到这里的记录。"
                                } else {
                                    "没有符合筛选条件的日志记录"
                                })
                                .color(palette.text_muted),
                            );
                        });
                    });
                return;
            }

            egui::ScrollArea::vertical()
                .id_salt(egui::Id::NULL.with("proxy_logs_scroll"))
                .max_height(420.0)
                .show(ui, |ui| {
                    for entry in &filtered {
                        let expanded = self.expanded_log_ids.contains(&entry.id);
                        let (st_text, st_color) = log_state_badge(&entry.state, palette);
                        let acc_text = entry
                            .account_email
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|e| display_email(e, mask_acc_email))
                            .unwrap_or_else(|| "-".to_string());
                        let mut model_str = entry.kiro_model.clone();
                        if entry.kiro_model == "auto" {
                            if let Some(ref up) = entry.upstream_model {
                                if up != "auto" && !up.is_empty() {
                                    model_str = format!("auto → {up}");
                                }
                            }
                        }
                        if let Some(ref eff) = entry.effort.as_deref().filter(|s| !s.is_empty()) {
                            model_str.push_str(&format!(" · {eff}"));
                        }

                        let row_bg = if self.selected_log_id == Some(entry.id) {
                            palette.primary_soft
                        } else {
                            palette.bg_block
                        };
                        Frame::new()
                            .fill(row_bg)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(format_log_time(entry.at)).monospace().size(11.5).color(palette.text_muted));
                                    badge_pill(ui, st_text, st_color);
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            protocol_label(&entry.protocol),
                                            if entry.stream { "流式" } else { "非流式" }
                                        ))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                    );
                                    ui.label(RichText::new(&model_str).monospace().strong().size(12.0));
                                    ui.label(RichText::new(acc_text).size(11.5).color(palette.text_muted));
                                    ui.label(
                                        RichText::new(format!(
                                            "入 {} / 出 {}",
                                            token_cell(entry.input_tokens, &entry.state),
                                            token_cell(entry.output_tokens, &entry.state)
                                        ))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                    );
                                    let dur = entry
                                        .duration_ms
                                        .map(|d| format!("{d}ms"))
                                        .unwrap_or_else(|| "…".to_string());
                                    let ft = entry
                                        .first_token_ms
                                        .map(|f| format!("（首字 {f}ms）"))
                                        .unwrap_or_default();
                                    ui.label(RichText::new(format!("{dur}{ft}")).size(11.5).color(palette.text_muted));
                                    if let Some(c) = entry.credits.filter(|&v| v > 0.0) {
                                        ui.label(
                                            RichText::new(format!("{} 积分", format_credits(Some(c), true)))
                                                .size(11.5)
                                                .strong()
                                                .color(palette.primary),
                                        );
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("详情").clicked() {
                                            self.selected_log_id = Some(entry.id);
                                        }
                                        if ui
                                            .small_button(if expanded { "收起" } else { "展开" })
                                            .clicked()
                                        {
                                            if expanded {
                                                self.expanded_log_ids.remove(&entry.id);
                                            } else {
                                                self.expanded_log_ids.insert(entry.id);
                                            }
                                        }
                                    });
                                });

                                if expanded {
                                    ui.add_space(4.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new(format!("路径: {}", entry.path)).monospace().size(11.5));
                                        ui.label(RichText::new(format!("客户端模型: {}", entry.model)).monospace().size(11.5));
                                        ui.label(RichText::new(format!("尝试: {} 次", entry.attempts)).size(11.5));
                                        if let Some(code) = entry.http_status {
                                            ui.label(RichText::new(format!("HTTP {code}")).size(11.5));
                                        }
                                        if let Some(ref ep) = entry.endpoint {
                                            ui.label(RichText::new(format!("端点: {}", endpoint_name(ep))).size(11.5));
                                        }
                                    });
                                    let sd = stream_detail_text(entry);
                                    if !sd.is_empty() {
                                        ui.label(RichText::new(format!("流事件: {sd}")).size(11.5).color(palette.text_muted));
                                    }
                                    if let Some(ref err) = entry.error {
                                        ui.label(RichText::new(format!("错误: {err}")).size(11.5).color(palette.danger));
                                    }
                                }
                            });
                        ui.add_space(4.0);
                    }
                });
        });
    }

    // ============ 7. 按账号消耗 ============

    fn render_usage_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let settings = get_settings();
        let mask_acc_email = settings.privacy_mode
            && settings.account_privacy_fields.iter().any(|f| f == "email");

        section_card(ui, palette, |ui| {
            ui.label(RichText::new("按账号消耗").size(15.0).strong());
            ui.add_space(6.0);
            for item in &self.usage {
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(display_email(&item.email, mask_acc_email))
                                    .strong()
                                    .size(12.5),
                            );
                            ui.label(
                                RichText::new(format!("{} 次请求", item.requests))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                            if item.failed > 0 {
                                ui.label(
                                    RichText::new(format!("{} 次失败", item.failed))
                                        .size(12.0)
                                        .color(palette.warning),
                                );
                            }
                            if let (Some(inp), Some(out)) = (item.input_tokens, item.output_tokens) {
                                ui.label(
                                    RichText::new(format!(
                                        "Tokens 入 {} / 出 {}",
                                        format_tokens(inp),
                                        format_tokens(out)
                                    ))
                                    .size(11.5)
                                    .color(palette.text_muted),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} 积分",
                                        format_credits(Some(item.credits), true)
                                    ))
                                    .strong()
                                    .size(12.5)
                                    .color(palette.primary),
                                );
                            });
                        });
                    });
                ui.add_space(4.0);
            }
        });
    }

    // ============ 8. 子弹窗：监听地址、风险确认、重新生成确认、客户端详情、执行进度、日志详情 ============

    fn render_listen_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let mut open = self.listen_open;
        modal_window(ctx, "proxy_listen_modal", "本地反代 URL", 460.0, &mut open, |ui| {
            ui.label(RichText::new("监听地址").strong().size(13.0));
            ui.add_space(4.0);
            ui.radio_value(
                &mut self.listen_allow_lan,
                false,
                "127.0.0.1　只有本机能连（推荐）",
            );
            ui.radio_value(
                &mut self.listen_allow_lan,
                true,
                "0.0.0.0　同一局域网的设备也能连",
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("端口：").strong().size(13.0));
                ui.add(
                    egui::TextEdit::singleline(&mut self.listen_port_buf)
                        .desired_width(120.0)
                        .hint_text("1024 - 65535"),
                );
            });

            let parsed_port = self.listen_port_buf.trim().parse::<u16>().ok();
            let port_changed = parsed_port.is_some_and(|p| p != self.config.port);

            if self.listen_allow_lan && !self.config.require_api_key {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("⚠ 局域网可访问但没开 API Key 校验，同网络的任何设备都能直接用你的额度")
                        .size(12.0)
                        .color(palette.danger),
                );
            } else if port_changed && self.clients.iter().any(|c| c.applied) {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("⚠ 改端口后，已一键写入的客户端里还是旧地址，需要对它们重新写入")
                        .size(12.0)
                        .color(palette.warning),
                );
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("取消").clicked() {
                    self.listen_open = false;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let save_btn = egui::Button::new(RichText::new("保存").color(Color32::WHITE))
                        .fill(palette.primary);
                    if ui.add(save_btn).clicked() {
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
            "⚠ 反代有风险，使用需谨慎",
            480.0,
            &mut open,
            |ui| {
                for line in [
                    "• 属于非官方用法，异常流量可能触发风控，账号有被限流甚至封禁的可能。",
                    "• 调用消耗的是你自己账号的积分，agent 自动多轮调用时消耗很快。",
                    "• 客户端发出的内容（源码、密钥等）会原样转发给上游，请保持 API Key 校验开启。",
                ] {
                    ui.label(RichText::new(line).size(12.5));
                    ui.add_space(4.0);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.start_confirm_open = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ok_btn = egui::Button::new(
                            RichText::new("我已知晓，确认启用").color(Color32::WHITE),
                        )
                        .fill(palette.primary);
                        if ui.add(ok_btn).clicked() {
                            self.start_confirm_open = false;
                            self.start_proxy_now();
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
                ui.label(RichText::new(msg).size(13.0));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        self.regen_confirm_open = false;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = egui::Button::new(RichText::new("重新生成").color(Color32::WHITE))
                            .fill(palette.danger);
                        if ui.add(btn).clicked() {
                            self.regen_confirm_open = false;
                            self.do_regenerate_default_key();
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
        let mut open = true;
        let mut close_now = false;

        modal_window(ctx, "proxy_client_detail_modal", meta.name, 620.0, &mut open, |ui| {
            ui.horizontal(|ui| {
                Self::draw_client_icon(ui, meta, 24.0);
                if let Some(ref st) = state {
                    if !st.installed {
                        badge_pill(ui, "未安装", palette.text_muted);
                    } else if st.applied {
                        badge_pill(ui, "已指向本反代", palette.success);
                    } else {
                        badge_pill(ui, "未配置", palette.text_muted);
                    }
                }
                let short_site = meta
                    .site
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .trim_end_matches('/');
                if ui
                    .add(egui::Button::new(RichText::new(short_site).size(12.0).color(palette.primary)).frame(false))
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

            if let Some(ref st) = state {
                if let Some(ref warn) = st.warning {
                    ui.add_space(8.0);
                    let color = if st.installed { palette.info } else { palette.warning };
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 20))
                        .stroke(Stroke::new(1.0, color))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(warn).size(12.0));
                                if !st.installed
                                    && ui
                                        .add(egui::Button::new(RichText::new("手动选择安装位置").size(12.0).color(palette.primary)).frame(false))
                                        .clicked()
                                {
                                    self.pick_client_install_path(&target);
                                }
                            });
                        });
                }

                if let Some(ref install_path) = st.install_path {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("安装位置").strong().size(12.5));
                        if st.custom_path == Some(true) {
                            badge_pill(ui, "手动指定", palette.info);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(install_path).monospace().size(11.5));
                        let pick_lbl = if st.custom_path == Some(true) {
                            "重新选择"
                        } else {
                            "更改"
                        };
                        if ui.small_button(pick_lbl).clicked() {
                            self.pick_client_install_path(&target);
                        }
                        if st.custom_path == Some(true) && ui.small_button("恢复自动检测").clicked() {
                            clear_custom_path(&target);
                            toast("success", "已恢复自动检测");
                            self.trigger_load_clients(true);
                        }
                    });
                }

                if let Some(ref cmd) = st.command {
                    ui.add_space(8.0);
                    ui.label(RichText::new("启动命令").strong().size(12.5));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(cmd).monospace().size(12.0));
                        if ui.small_button("复制").clicked() {
                            let _ = copy_to_clipboard(cmd);
                            toast("success", "命令已复制");
                        }
                    });
                }

                if !st.paths.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("配置文件").strong().size(12.5));
                    for p in &st.paths {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(p).monospace().size(11.5).color(palette.text_muted));
                            if ui.small_button("定位文件").clicked() {
                                Self::reveal_path_or_parent(p);
                            }
                            if ui.small_button("复制路径").clicked() {
                                let _ = copy_to_clipboard(p);
                                toast("success", "路径已复制");
                            }
                        });
                    }
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if !st.installed {
                        let lbl = if self.clients_loading { "检测中…" } else { "⟳ 重新检测" };
                        if ui.add_enabled(!self.clients_loading, egui::Button::new(lbl)).clicked() {
                            self.trigger_load_clients(true);
                        }
                    }

                    let apply_btn = egui::Button::new(
                        RichText::new("一键写入").color(Color32::WHITE),
                    )
                    .fill(palette.primary);
                    if ui
                        .add_enabled(st.installed, apply_btn)
                        .on_disabled_hover_text(st.warning.as_deref().unwrap_or("未检测到安装"))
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

                    if ui
                        .add_enabled(st.has_backup, egui::Button::new("↩ 还原"))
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

                    let open_verb = if meta.is_cli {
                        "打开终端运行"
                    } else if st.app_running == Some(true) {
                        "重启"
                    } else {
                        "打开"
                    };
                    if ui
                        .add_enabled(
                            st.installed && !self.launching_client,
                            egui::Button::new(format!("▶ {open_verb}")),
                        )
                        .clicked()
                    {
                        self.trigger_open_client(&target);
                    }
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

        modal_window(ctx, "proxy_client_prompt_modal", &title, 720.0, &mut open, |ui| {
            // 步骤条
            ui.horizontal(|ui| {
                let s0 = if prompt.stage == PromptStage::Confirm {
                    palette.primary
                } else {
                    palette.success
                };
                let s1 = match prompt.stage {
                    PromptStage::Confirm => palette.text_muted,
                    PromptStage::Running => palette.primary,
                    PromptStage::Done => palette.success,
                    PromptStage::Failed => palette.danger,
                };
                let s2 = match prompt.stage {
                    PromptStage::Done => palette.success,
                    PromptStage::Failed => palette.danger,
                    _ => palette.text_muted,
                };
                badge_pill(ui, "1. 确认改动", s0);
                ui.label("→");
                badge_pill(ui, &format!("2. {verb}配置"), s1);
                ui.label("→");
                badge_pill(ui, "3. 完成", s2);
            });
            ui.add_space(10.0);

            match prompt.stage {
                PromptStage::Confirm => {
                    for line in self.client_confirm_lines(&prompt.target, prompt.action) {
                        ui.label(RichText::new(format!("• {line}")).size(12.5));
                        ui.add_space(3.0);
                    }
                    let paths = self
                        .clients
                        .iter()
                        .find(|c| c.target == prompt.target)
                        .map(|c| c.paths.clone())
                        .unwrap_or_default();
                    if !paths.is_empty() {
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(palette.bg_block)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                for p in &paths {
                                    ui.label(RichText::new(p).monospace().size(11.5).color(palette.text_muted));
                                }
                            });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            close_now = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let fill = if prompt.action == ClientActionKind::Restore {
                                palette.danger
                            } else {
                                palette.primary
                            };
                            let btn = egui::Button::new(
                                RichText::new(format!("开始{verb}")).color(Color32::WHITE),
                            )
                            .fill(fill);
                            if ui.add(btn).clicked() {
                                trigger_run = Some((prompt.target.clone(), prompt.action));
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
                    ui.label(RichText::new(latest).strong().size(13.0).color(palette.primary));
                    if !self.progress_lines.is_empty() {
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt(egui::Id::NULL.with("proxy_client_progress_scroll"))
                                    .max_height(200.0)
                                    .stick_to_bottom(true)
                                    .show(ui, |ui| {
                                        for line in &self.progress_lines {
                                            ui.label(RichText::new(line).monospace().size(11.5));
                                        }
                                    });
                            });
                    }
                }
                PromptStage::Failed => {
                    ui.label(
                        RichText::new(format!("{} 配置{verb}失败", meta.name))
                            .strong()
                            .size(14.0)
                            .color(palette.danger),
                    );
                    if let Some(ref err) = prompt.error {
                        ui.add_space(4.0);
                        ui.label(RichText::new(err).size(12.5).color(palette.danger));
                    }
                    if !self.progress_lines.is_empty() {
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .id_salt(egui::Id::NULL.with("proxy_client_fail_scroll"))
                                    .max_height(180.0)
                                    .show(ui, |ui| {
                                        let tail_start = self.progress_lines.len().saturating_sub(16);
                                        for line in &self.progress_lines[tail_start..] {
                                            ui.label(RichText::new(line).monospace().size(11.5));
                                        }
                                    });
                            });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("关闭").clicked() {
                            close_now = true;
                        }
                        if ui.button("复制日志").clicked() {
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
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = egui::Button::new(RichText::new("重试").color(Color32::WHITE))
                                .fill(palette.primary);
                            if ui.add(btn).clicked() {
                                trigger_run = Some((prompt.target.clone(), prompt.action));
                            }
                        });
                    });
                }
                PromptStage::Done => {
                    ui.label(
                        RichText::new(format!("✓ {} 配置已{verb}", meta.name))
                            .strong()
                            .size(14.5)
                            .color(palette.success),
                    );
                    ui.add_space(4.0);
                    ui.label(RichText::new(meta.restart_hint).size(12.5).color(palette.text_muted));

                    if prompt.action == ClientActionKind::Apply {
                        if let Some(ref cmd) = prompt.command {
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(palette.bg_block)
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(RichText::new("终端执行：").size(12.0).color(palette.text_muted));
                                        ui.label(RichText::new(cmd).monospace().size(12.0));
                                        if ui.small_button("复制").clicked() {
                                            let _ = copy_to_clipboard(cmd);
                                            toast("success", "命令已复制");
                                        }
                                    });
                                });
                        }
                    }

                    if let Some(ref warn) = prompt.warning {
                        ui.add_space(8.0);
                        ui.label(RichText::new(format!("⚠ {warn}")).size(12.0).color(palette.warning));
                    }

                    ui.add_space(12.0);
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
                        if ui
                            .add_enabled(!self.launching_client, egui::Button::new("稍后自己来"))
                            .clicked()
                        {
                            close_now = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = egui::Button::new(
                                RichText::new(format!("立即{open_verb} {}", meta.name))
                                    .color(Color32::WHITE),
                            )
                            .fill(palette.primary);
                            if ui.add_enabled(!self.launching_client, btn).clicked() {
                                self.trigger_open_client(&prompt.target);
                            }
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

    fn render_log_detail_drawer(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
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

        side_drawer(ctx, "proxy_log_detail_drawer", "请求详情", 520.0, &mut open, |ui| {
            let (st_text, st_color) = log_state_badge(&entry.state, palette);
            ui.horizontal(|ui| {
                badge_pill(ui, st_text, st_color);
                if let Some(code) = entry.http_status {
                    ui.label(RichText::new(format!("HTTP {code}")).monospace().size(12.5));
                }
                ui.label(
                    RichText::new(format_full_datetime(Some(entry.at)))
                        .monospace()
                        .size(12.0)
                        .color(palette.text_muted),
                );
            });

            ui.add_space(10.0);
            egui::Grid::new(egui::Id::NULL.with("proxy_log_detail_grid"))
                .num_columns(2)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    let mut row = |k: &str, v: String| {
                        ui.label(RichText::new(k).size(12.0).color(palette.text_muted));
                        ui.label(RichText::new(v).monospace().size(12.0));
                        ui.end_row();
                    };
                    row(
                        "协议",
                        format!(
                            "{} {}",
                            protocol_label(&entry.protocol),
                            if entry.stream { "流式" } else { "非流式" }
                        ),
                    );
                    row("路径", entry.path.clone());
                    row("客户端模型", entry.model.clone());
                    row(
                        "实际模型",
                        format!(
                            "{} · {}",
                            entry.kiro_model,
                            entry.effort.as_deref().filter(|s| !s.is_empty()).unwrap_or("上游默认档位")
                        ),
                    );
                    row(
                        "账号",
                        entry
                            .account_email
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|e| display_email(e, mask_acc_email))
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    row("尝试次数", entry.attempts.to_string());
                    row(
                        "耗时",
                        entry
                            .duration_ms
                            .map(|d| format!("{d}ms"))
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    let ft_str = match entry.first_token_ms {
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
                    row("首字", ft_str);
                    row("输入类型", input_types_label(&entry.input_types));
                    row(
                        "输出类型",
                        output_types_label(&entry.output_types, &entry.state),
                    );
                    row(
                        "Token",
                        format!(
                            "入 {} / 出 {}",
                            entry
                                .input_tokens
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            entry
                                .output_tokens
                                .map(|v| v.to_string())
                                .unwrap_or_else(|| "-".to_string())
                        ),
                    );
                    row(
                        "积分",
                        entry
                            .credits
                            .map(|c| format_credits(Some(c), true))
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    if entry.state == "success" {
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
                        row("上游回报模型", up_text);
                    }
                    row(
                        "上游端点",
                        entry
                            .endpoint
                            .as_deref()
                            .map(|ep| format!("{}（{ep}）", endpoint_name(ep)))
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    let sd = stream_detail_text(&entry);
                    if !sd.is_empty() {
                        row("流详情", sd);
                    }
                });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("使用 Key：").size(12.0).color(palette.text_muted));
                if let Some(ref kv) = entry.key_value {
                    if ui
                        .add(egui::Button::new(RichText::new(kv).monospace().size(12.0).color(palette.primary)).frame(false))
                        .on_hover_text("点击复制完整 API Key")
                        .clicked()
                    {
                        let _ = copy_to_clipboard(kv);
                        toast("success", "API Key 已复制");
                    }
                } else if let Some(ref kn) = entry.key_name {
                    ui.label(RichText::new(kn).size(12.0));
                } else {
                    ui.label(
                        RichText::new("未带 Key（未开启强制校验时允许）")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                }
            });

            if !entry.retries.is_empty() {
                ui.add_space(10.0);
                ui.label(RichText::new("重试过程").strong().size(13.0));
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        for line in &entry.retries {
                            ui.label(RichText::new(line).size(12.0).color(palette.warning));
                        }
                    });
            }

            if let Some(ref err) = entry.error {
                ui.add_space(10.0);
                ui.label(RichText::new("错误").strong().size(13.0).color(palette.danger));
                Frame::new()
                    .fill(palette.bg_block)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(err).monospace().size(12.0).color(palette.danger));
                    });
            }
        });

        if !open {
            self.selected_log_id = None;
        }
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
