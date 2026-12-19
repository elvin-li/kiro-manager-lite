// API 反代（第三方供应商）视图：本机转发控制、供应商列表、13 客户端接入与请求日志
use crate::desktop::browser::open_url;
use crate::events::{repaint, toast, AppEvent};
use crate::i18n::{t, t_fmt, tr};
use crate::proxy::clients::{
    open_proxy_client, pick_relay_protocol, target_protocols, ClientApplyInfo,
};
use crate::proxy::{
    apply_relay_client, close_relay_and_restore_all, get_client_connection_map,
    list_proxy_clients, restore_relay_client,
};
use crate::relay::{
    clear_relay_request_logs, delete_relay_provider, disable_relay_server, format_token_count,
    get_relay_log_stats, get_relay_logs, list_relay_state, relay_server_status,
    reorder_relay_providers, select_relay_provider, set_relay_server_port, start_relay_server,
    stop_relay_server, test_relay_latency, RelayLogStats, RELAY_LOG_CAPACITY,
};
use crate::runtime::spawn;
use crate::store::get_proxy_config;
use crate::types::{
    ProxyClientConnection, ProxyClientState, RelayCloseResult, RelayLatencyResult, RelayLogEntry,
    RelayProvider, RelayServerStatus, RelayState, DEFAULT_RELAY_SERVER_PORT,
};
use crate::ui::helpers::{copy_to_clipboard, format_full_datetime, format_log_time};
use crate::ui::icons::Icon;
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{RelayModalRequest, UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_tag, chip_toggle, hover_shadow, modal_window, section_card, status_dot_pill,
    strong, BtnKind, BtnSize, TagColor,
};
use egui::{
    pos2, Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Rect, RichText,
    Sense, Shadow, Stroke, Vec2,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const PROGRESS_LINE_LIMIT: usize = 200;
const LOG_PAGE_SIZE: usize = 20;

#[derive(Clone, Copy)]
struct RelayClientMeta {
    target: &'static str,
    name: &'static str,
    vendor: &'static str,
    site: &'static str,
    is_cli: bool,
}

const RELAY_CLIENT_METAS: &[RelayClientMeta] = &[
    RelayClientMeta {
        target: "claudeCode",
        name: "Claude Code CLI",
        vendor: "Anthropic",
        site: "https://claude.com/product/claude-code",
        is_cli: true,
    },
    RelayClientMeta {
        target: "codex",
        name: "Codex CLI",
        vendor: "OpenAI",
        site: "https://developers.openai.com/codex/cli",
        is_cli: true,
    },
    RelayClientMeta {
        target: "deepseek",
        name: "DeepSeek Harness Web",
        vendor: "DeepSeek",
        site: "https://github.com/deepseek-ai/deepseek-harness",
        is_cli: true,
    },
    RelayClientMeta {
        target: "claudeApp",
        name: "Claude Code",
        vendor: "Anthropic",
        site: "https://claude.ai/download",
        is_cli: false,
    },
    RelayClientMeta {
        target: "codexApp",
        name: "Codex",
        vendor: "OpenAI",
        site: "https://openai.com/codex",
        is_cli: false,
    },
    RelayClientMeta {
        target: "deepseekApp",
        name: "DeepSeek Harness",
        vendor: "DeepSeek",
        site: "https://deepseek.com/harness",
        is_cli: false,
    },
    RelayClientMeta {
        target: "kiroIde",
        name: "Kiro IDE",
        vendor: "AWS",
        site: "https://kiro.dev/",
        is_cli: false,
    },
    RelayClientMeta {
        target: "cursor",
        name: "Cursor",
        vendor: "Anysphere",
        site: "https://cursor.com",
        is_cli: false,
    },
    RelayClientMeta {
        target: "vscode",
        name: "VS Code",
        vendor: "Microsoft",
        site: "https://code.visualstudio.com",
        is_cli: false,
    },
    RelayClientMeta {
        target: "workbuddy",
        name: "WorkBuddy",
        vendor: "Tencent",
        site: "https://www.workbuddy.cn",
        is_cli: false,
    },
    RelayClientMeta {
        target: "qoder",
        name: "Qoder CN",
        vendor: "Alibaba",
        site: "https://qoder.com.cn",
        is_cli: false,
    },
    RelayClientMeta {
        target: "zcode",
        name: "ZCode",
        vendor: "Z.ai",
        site: "https://zcode.z.ai",
        is_cli: false,
    },
    RelayClientMeta {
        target: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot AI",
        site: "https://www.kimi.com/code",
        is_cli: false,
    },
];

fn client_meta(target: &str) -> &'static RelayClientMeta {
    RELAY_CLIENT_METAS
        .iter()
        .find(|m| m.target == target)
        .unwrap_or(&RELAY_CLIENT_METAS[0])
}

fn protocol_label(proto: &str) -> &'static str {
    match proto {
        "anthropic" => "Anthropic",
        "openai" | "openai-chat" => "OpenAI Chat",
        "responses" | "openai-responses" => "OpenAI Responses",
        _ => "Unknown",
    }
}

fn protocol_tag_color(proto: &str) -> TagColor {
    match proto {
        "anthropic" => TagColor::Warning,
        "openai" | "openai-chat" => TagColor::Success,
        "responses" | "openai-responses" => TagColor::Processing,
        _ => TagColor::Default,
    }
}

fn format_protocols_needed(target: &str) -> String {
    let sep = t("relay.protocolOr");
    target_protocols(target)
        .iter()
        .map(|p| protocol_label(p))
        .collect::<Vec<_>>()
        .join(&sep)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum LogFilter {
    #[default]
    All,
    Active,
    Success,
    Error,
}

#[derive(Default)]
struct RelayAsyncInbox {
    server_done: Option<Result<RelayServerStatus, String>>,
    port_saved: Option<(u16, Result<RelayServerStatus, String>)>,
    close_done: Option<RelayCloseResult>,
    latency_done: Option<(String, RelayLatencyResult)>,
    clients_loaded: Option<Vec<ProxyClientState>>,
    client_apply_done: Option<(String, Result<(), String>)>,
    client_restore_done: Option<(String, Result<(), String>)>,
    client_open_done: Option<(String, Result<(), String>)>,
}

pub struct RelayViewState {
    initialized: bool,
    relay_state: RelayState,
    server_status: RelayServerStatus,
    port_buf: String,
    port_modal_open: bool,

    clients: Vec<ProxyClientState>,
    connections: HashMap<String, ProxyClientConnection>,
    clients_loading: bool,
    client_detail_target: Option<String>,
    client_busy: bool,

    progress_target: Option<String>,
    progress_lines: Vec<String>,

    server_busy: bool,
    close_confirm_open: bool,
    delete_target: Option<RelayProvider>,
    clear_logs_confirm_open: bool,

    latency_map: HashMap<String, RelayLatencyResult>,
    latency_busy: HashMap<String, bool>,

    logs: Vec<RelayLogEntry>,
    stats: RelayLogStats,
    log_search: String,
    log_filter: LogFilter,
    log_page: usize,
    selected_log_id: Option<u64>,

    inbox: Arc<Mutex<RelayAsyncInbox>>,
}

impl Default for RelayViewState {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayViewState {
    pub fn new() -> Self {
        Self {
            initialized: false,
            relay_state: RelayState::default(),
            server_status: RelayServerStatus {
                port: DEFAULT_RELAY_SERVER_PORT,
                ..Default::default()
            },
            port_buf: DEFAULT_RELAY_SERVER_PORT.to_string(),
            port_modal_open: false,
            clients: Vec::new(),
            connections: HashMap::new(),
            clients_loading: false,
            client_detail_target: None,
            client_busy: false,
            progress_target: None,
            progress_lines: Vec::new(),
            server_busy: false,
            close_confirm_open: false,
            delete_target: None,
            clear_logs_confirm_open: false,
            latency_map: HashMap::new(),
            latency_busy: HashMap::new(),
            logs: Vec::new(),
            stats: RelayLogStats::default(),
            log_search: String::new(),
            log_filter: LogFilter::All,
            log_page: 0,
            selected_log_id: None,
            inbox: Arc::new(Mutex::new(RelayAsyncInbox::default())),
        }
    }

    pub fn on_event(&mut self, ev: &AppEvent) {
        match ev {
            AppEvent::RelayStatusChanged(status) => {
                self.server_status = status.clone();
                if !self.port_modal_open {
                    self.port_buf = status.port.to_string();
                }
                self.relay_state = list_relay_state();
                self.connections = get_client_connection_map();
            }
            AppEvent::RelayLogUpdated(maybe_entry) => match maybe_entry {
                None => {
                    self.logs.clear();
                    self.stats = RelayLogStats::default();
                    self.log_page = 0;
                    self.selected_log_id = None;
                }
                Some(entry) => {
                    if let Some(slot) = self.logs.iter_mut().find(|e| e.id == entry.id) {
                        *slot = entry.clone();
                    } else {
                        self.logs.insert(0, entry.clone());
                        if self.logs.len() > RELAY_LOG_CAPACITY {
                            self.logs.truncate(RELAY_LOG_CAPACITY);
                        }
                    }
                    self.stats = get_relay_log_stats();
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
            AppEvent::ProxyStatusChanged(_) => {
                self.connections = get_client_connection_map();
            }
            AppEvent::LanguageChanged(_) => {}
            _ => {}
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        if !self.initialized {
            self.initialized = true;
            self.reload_sync_state();
            self.trigger_load_clients();
        }

        self.drain_inbox();

        let palette = shared.palette;
        self.render_server_card(ui, palette);
        ui.add_space(16.0);
        self.render_providers_card(ui, shared);
        ui.add_space(16.0);
        self.render_clients_card(ui, palette);
        ui.add_space(16.0);
        self.render_logs_card(ui, palette);

        let ctx = ui.ctx().clone();
        self.render_port_modal(&ctx, palette);
        self.render_close_confirm_modal(&ctx, palette);
        self.render_delete_confirm_modal(&ctx, palette);
        self.render_clear_logs_confirm_modal(&ctx, palette);
        self.render_client_detail_modal(&ctx, palette);
        self.render_log_detail_modal(&ctx, palette);
    }

    fn reload_sync_state(&mut self) {
        self.relay_state = list_relay_state();
        self.server_status = relay_server_status();
        self.port_buf = self.server_status.port.to_string();
        self.connections = get_client_connection_map();
        self.logs = get_relay_logs(None);
        self.stats = get_relay_log_stats();
    }

    fn drain_inbox(&mut self) {
        let (
            server_done,
            port_saved,
            close_done,
            latency_done,
            clients_loaded,
            client_apply_done,
            client_restore_done,
            client_open_done,
        ) = {
            let mut g = self.inbox.lock().unwrap();
            (
                g.server_done.take(),
                g.port_saved.take(),
                g.close_done.take(),
                g.latency_done.take(),
                g.clients_loaded.take(),
                g.client_apply_done.take(),
                g.client_restore_done.take(),
                g.client_open_done.take(),
            )
        };

        if let Some(res) = server_done {
            self.server_busy = false;
            match res {
                Ok(st) => {
                    self.server_status = st;
                    self.port_buf = self.server_status.port.to_string();
                }
                Err(e) => {
                    toast("error", format!("{}: {e}", t("relay.serverStartFailed")));
                }
            }
        }

        if let Some((port, res)) = port_saved {
            self.server_busy = false;
            match res {
                Ok(st) => {
                    self.server_status = st;
                    self.port_buf = port.to_string();
                    self.port_modal_open = false;
                    let relay_count = self.connected_relay_count();
                    let port_str = port.to_string();
                    if relay_count > 0 {
                        let cnt_str = relay_count.to_string();
                        toast(
                            "success",
                            t_fmt(
                                "relay.portSavedReapply",
                                &[("port", &port_str), ("count", &cnt_str)],
                            ),
                        );
                    } else {
                        toast("success", t_fmt("relay.portSaved", &[("port", &port_str)]));
                    }
                }
                Err(e) => {
                    toast("error", e);
                }
            }
        }

        if let Some(res) = close_done {
            self.server_busy = false;
            self.close_confirm_open = false;
            self.connections = get_client_connection_map();
            self.server_status = relay_server_status();
            self.trigger_load_clients();
            if res.failures.is_empty() {
                let cnt = res.restored.len().to_string();
                toast("success", t_fmt("relay.closed", &[("count", &cnt)]));
            } else {
                toast(
                    "error",
                    format!("{}: {}", t("relay.closeFailed"), res.failures.join("；")),
                );
            }
        }

        if let Some((id, res)) = latency_done {
            self.latency_busy.remove(&id);
            self.latency_map.insert(id, res);
        }

        if let Some(list) = clients_loaded {
            self.clients_loading = false;
            self.clients = list;
            self.connections = get_client_connection_map();
        }

        if let Some((target, res)) = client_apply_done {
            self.client_busy = false;
            self.connections = get_client_connection_map();
            self.trigger_load_clients();
            match res {
                Ok(()) => {
                    let meta = client_meta(&target);
                    toast("success", format!("{} · {}", meta.name, t("relay.applyCurrent")));
                    self.client_detail_target = None;
                }
                Err(e) => toast("error", e),
            }
        }

        if let Some((target, res)) = client_restore_done {
            self.client_busy = false;
            self.connections = get_client_connection_map();
            self.trigger_load_clients();
            match res {
                Ok(()) => {
                    let meta = client_meta(&target);
                    toast("success", format!("{} · {}", meta.name, tr("proxy.restore", "已还原")));
                    self.client_detail_target = None;
                }
                Err(e) => toast("error", e),
            }
        }

        if let Some((target, res)) = client_open_done {
            self.client_busy = false;
            match res {
                Ok(()) => {
                    let meta = client_meta(&target);
                    toast("success", format!("{} {}", meta.name, tr("proxy.opened", "已启动")));
                }
                Err(e) => toast("error", e),
            }
        }
    }

    fn current_provider(&self) -> Option<&RelayProvider> {
        let id = self.relay_state.current_id.as_deref()?;
        self.relay_state.providers.iter().find(|p| p.id == id)
    }

    fn connected_relay_count(&self) -> usize {
        self.connections
            .values()
            .filter(|c| matches!(c, ProxyClientConnection::Relay { .. }))
            .count()
    }

    fn provider_name_by_id(&self, id: &str) -> Option<&str> {
        self.relay_state
            .providers
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.as_str())
    }

    fn base_url(&self) -> String {
        if !self.server_status.base_url.is_empty() {
            self.server_status.base_url.clone()
        } else {
            format!("http://127.0.0.1:{}", self.server_status.port)
        }
    }

    fn trigger_load_clients(&mut self) {
        self.clients_loading = true;
        let port = self.server_status.port;
        let info = ClientApplyInfo {
            base_url: format!("http://127.0.0.1:{port}"),
            api_key: String::new(),
            model: String::new(),
            effort: String::new(),
            models: Vec::new(),
        };
        let inbox = self.inbox.clone();
        spawn(async move {
            let list = list_proxy_clients(&info).await;
            inbox.lock().unwrap().clients_loaded = Some(list);
            repaint();
        });
    }

    fn trigger_start_server(&mut self) {
        if self.server_busy {
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = start_relay_server().await;
            inbox.lock().unwrap().server_done = Some(res);
            repaint();
        });
    }

    fn trigger_stop_server(&mut self) {
        if self.server_busy {
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            stop_relay_server();
            let st = relay_server_status();
            inbox.lock().unwrap().server_done = Some(Ok(st));
            repaint();
        });
    }

    fn trigger_save_port(&mut self) {
        let Ok(port) = self.port_buf.trim().parse::<u16>() else {
            toast("error", t("relay.portInvalid"));
            return;
        };
        if port < 1024 {
            toast("error", t("relay.portInvalid"));
            return;
        }
        let proxy_port = get_proxy_config().port;
        if port == proxy_port {
            let p_str = port.to_string();
            toast("error", t_fmt("relay.portSameAsProxy", &[("port", &p_str)]));
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = set_relay_server_port(port).await;
            inbox.lock().unwrap().port_saved = Some((port, res));
            repaint();
        });
    }

    fn trigger_close_and_restore_all(&mut self) {
        if self.server_busy {
            return;
        }
        self.server_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let result = close_relay_and_restore_all().await;
            if result.failures.is_empty() {
                disable_relay_server().await;
            }
            inbox.lock().unwrap().close_done = Some(result);
            repaint();
        });
    }

    fn trigger_latency_test(&mut self, provider: &RelayProvider) {
        if self.latency_busy.contains_key(&provider.id) {
            return;
        }
        let id = provider.id.clone();
        let base_url = provider.base_url.clone();
        let api_key = provider.api_key.clone();
        self.latency_busy.insert(id.clone(), true);
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = test_relay_latency(&base_url, &api_key).await;
            inbox.lock().unwrap().latency_done = Some((id, res));
            repaint();
        });
    }

    fn trigger_apply_client(&mut self, target: String, provider: RelayProvider) {
        self.client_busy = true;
        let port = self.server_status.port;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = apply_relay_client(&target, &provider, port).await.map(|_| ());
            inbox.lock().unwrap().client_apply_done = Some((target, res));
            repaint();
        });
    }

    fn trigger_restore_client(&mut self, target: String) {
        self.client_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = restore_relay_client(&target).await.map(|_| ());
            inbox.lock().unwrap().client_restore_done = Some((target, res));
            repaint();
        });
    }

    fn trigger_open_client(&mut self, target: String) {
        self.client_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = open_proxy_client(&target).await;
            inbox.lock().unwrap().client_open_done = Some((target, res));
            repaint();
        });
    }

    // ============ 1. 本机转发控制卡 ============

    fn render_server_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let base_url = self.base_url();
        let running = self.server_status.running;
        let disabled = self.server_status.disabled;
        let relay_connected = self.connected_relay_count();
        let kiro_owned_by_relay = matches!(
            self.connections.get("kiroIde"),
            Some(ProxyClientConnection::Relay { .. })
        );
        let current_name = self
            .current_provider()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| t("relay.badgeNoProvider"));

        let mut want_start = false;
        let mut want_stop = false;
        let mut want_open_port = false;
        let mut want_close_confirm = false;

        section_card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong(t("relay.title"), 18.0).color(palette.text_primary));
                let (dot_lbl, dot_col) = if running {
                    (t("relay.serverRunning"), palette.success)
                } else if disabled {
                    (tr("relay.serverDisabled", "已关闭"), palette.text_muted)
                } else {
                    (t("relay.serverStopped"), palette.warning)
                };
                status_dot_pill(ui, &dot_lbl, dot_col);
                ant_tag(
                    ui,
                    palette,
                    &t_fmt("relay.currentProviderTag", &[("name", &current_name)]),
                    if self.current_provider().is_some() {
                        TagColor::Processing
                    } else {
                        TagColor::Default
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_enabled_ui(!self.server_busy, |ui| {
                        if ant_button(
                            ui,
                            palette,
                            &tr("relay.closeAndRestoreAll", "关闭反代并恢复全部客户端"),
                            BtnKind::Danger,
                            BtnSize::Middle,
                            Some(Icon::Power),
                        )
                        .clicked()
                        {
                            want_close_confirm = true;
                        }
                        if running {
                            if ant_button(
                                ui,
                                palette,
                                &tr("proxy.stop", "停止"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Power),
                            )
                            .clicked()
                            {
                                want_stop = true;
                            }
                        } else if ant_button(
                            ui,
                            palette,
                            &t("relay.serverStart"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Zap),
                        )
                        .clicked()
                        {
                            want_start = true;
                        }
                    });
                });
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        t("relay.connectedClients"),
                        relay_connected
                    ))
                    .size(12.5)
                    .color(palette.text_muted),
                );
                ui.label(
                    RichText::new(format!(
                        "Kiro IDE: {}",
                        if kiro_owned_by_relay {
                            t("relay.badgeOnRelayShort")
                        } else {
                            tr("proxy.notApplied", "未接入")
                        }
                    ))
                    .size(12.5)
                    .color(if kiro_owned_by_relay {
                        palette.primary
                    } else {
                        palette.text_muted
                    }),
                );
            });

            if let Some(ref err) = self.server_status.error {
                ui.add_space(10.0);
                let (bg, border, fg) = palette.tag(TagColor::Error);
                Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.label(RichText::new(err).size(12.5).color(fg));
                    });
            }

            ui.add_space(12.0);
            paint_divider(ui, palette.border_secondary);
            ui.add_space(12.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(strong(t("relay.serverLabel"), 13.0).color(palette.text_primary));
                Frame::new()
                    .fill(palette.bg_code)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(&base_url)
                                .monospace()
                                .size(12.5)
                                .color(palette.text_primary),
                        );
                    });
                if ant_button(
                    ui,
                    palette,
                    &tr("common.copy", "复制"),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Copy),
                )
                .clicked()
                {
                    let _ = copy_to_clipboard(&base_url);
                    toast("success", tr("proxy.addressCopied", "地址已复制"));
                }
                if ant_button(
                    ui,
                    palette,
                    &t("relay.changePort"),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Settings),
                )
                .clicked()
                {
                    want_open_port = true;
                }
                ui.label(
                    RichText::new(format!(
                        "{base_url}/v1/messages  ·  {base_url}/v1/chat/completions  ·  {base_url}/v1/responses"
                    ))
                    .monospace()
                    .size(11.5)
                    .color(palette.text_muted),
                );
            });

            if !running && !disabled && self.relay_state.providers.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(t("relay.serverIdle"))
                        .size(12.0)
                        .color(palette.text_muted),
                );
            }
        });

        if want_start {
            self.trigger_start_server();
        }
        if want_stop {
            self.trigger_stop_server();
        }
        if want_open_port {
            self.port_buf = self.server_status.port.to_string();
            self.port_modal_open = true;
        }
        if want_close_confirm {
            self.close_confirm_open = true;
        }
    }

    // ============ 2. 供应商列表卡 ============

    fn render_providers_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let palette = shared.palette;
        let providers = self.relay_state.providers.clone();
        let current_id = self.relay_state.current_id.clone();

        let mut want_add_hdr = false;
        let mut want_add_empty = false;
        let mut want_edit: Option<String> = None;
        let mut want_models: Option<String> = None;
        let mut want_select: Option<String> = None;
        let mut want_delete: Option<RelayProvider> = None;
        let mut want_move: Option<(usize, isize)> = None;
        let mut want_latency: Option<RelayProvider> = None;

        ant_card_headered(
            ui,
            palette,
            &tr("relay.providersTitle", "供应商"),
            &format!("（{}）", providers.len()),
            |ui| {
                if ant_button(
                    ui,
                    palette,
                    &t("relay.addProvider"),
                    BtnKind::Primary,
                    BtnSize::Small,
                    Some(Icon::Plus),
                )
                .clicked()
                {
                    want_add_hdr = true;
                }
            },
            |ui| {
                if providers.is_empty() {
                    ui.add_space(16.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(t("relay.emptyProviders"))
                                .size(13.0)
                                .color(palette.text_muted),
                        );
                        ui.add_space(10.0);
                        if ant_button(
                            ui,
                            palette,
                            &t("relay.addProvider"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Plus),
                        )
                        .clicked()
                        {
                            want_add_empty = true;
                        }
                    });
                    ui.add_space(16.0);
                    return;
                }

                let len = providers.len();
                for (idx, provider) in providers.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(10.0);
                    }
                    let is_current = current_id.as_deref() == Some(provider.id.as_str());
                    let border_col = if is_current {
                        palette.primary
                    } else {
                        palette.border
                    };
                    let latency = self.latency_map.get(&provider.id);
                    let latency_busy = self.latency_busy.contains_key(&provider.id);

                    Frame::new()
                        .fill(palette.bg_block)
                        .stroke(Stroke::new(if is_current { 1.5 } else { 1.0 }, border_col))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(14, 12))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    strong(&provider.name, 14.5).color(palette.text_primary),
                                );
                                if is_current {
                                    ant_tag(
                                        ui,
                                        palette,
                                        &t("relay.currentBadge"),
                                        TagColor::Processing,
                                    );
                                }
                                let model_cnt = provider.models.len().to_string();
                                ant_tag(
                                    ui,
                                    palette,
                                    &if provider.models.is_empty() {
                                        t("relay.noModels")
                                    } else {
                                        t_fmt("relay.modelCount", &[("count", &model_cnt)])
                                    },
                                    if provider.models.is_empty() {
                                        TagColor::Warning
                                    } else {
                                        TagColor::Default
                                    },
                                );
                                if let Some(res) = latency {
                                    let (lbl, col) = if res.ok {
                                        let ms = res.latency_ms.unwrap_or(0);
                                        let color = if ms < 300 {
                                            TagColor::Success
                                        } else if ms < 1000 {
                                            TagColor::Warning
                                        } else {
                                            TagColor::Error
                                        };
                                        let ms_s = ms.to_string();
                                        (t_fmt("relay.latencyMs", &[("ms", &ms_s)]), color)
                                    } else {
                                        (t("relay.latencyUnreachable"), TagColor::Error)
                                    };
                                    ant_tag(ui, palette, &lbl, col);
                                } else {
                                    ui.label(
                                        RichText::new(t("relay.untested"))
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                }

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if ant_button(
                                        ui,
                                        palette,
                                        "",
                                        BtnKind::Danger,
                                        BtnSize::Small,
                                        Some(Icon::Trash),
                                    )
                                    .on_hover_text(tr("common.delete", "删除"))
                                    .clicked()
                                    {
                                        want_delete = Some(provider.clone());
                                    }
                                    if ant_button(
                                        ui,
                                        palette,
                                        &tr("relay.manageModels", "模型"),
                                        BtnKind::Default,
                                        BtnSize::Small,
                                        Some(Icon::Sliders),
                                    )
                                    .clicked()
                                    {
                                        want_models = Some(provider.id.clone());
                                    }
                                    if ant_button(
                                        ui,
                                        palette,
                                        &tr("common.edit", "编辑"),
                                        BtnKind::Default,
                                        BtnSize::Small,
                                        Some(Icon::Edit),
                                    )
                                    .clicked()
                                    {
                                        want_edit = Some(provider.id.clone());
                                    }
                                    ui.add_enabled_ui(!latency_busy, |ui| {
                                        let lbl = if latency_busy {
                                            "…"
                                        } else {
                                            &t("relay.testLatency")
                                        };
                                        if ant_button(
                                            ui,
                                            palette,
                                            lbl,
                                            BtnKind::Default,
                                            BtnSize::Small,
                                            Some(Icon::Activity),
                                        )
                                        .clicked()
                                        {
                                            want_latency = Some(provider.clone());
                                        }
                                    });
                                    if !is_current
                                        && ant_button(
                                            ui,
                                            palette,
                                            &t("relay.setCurrent"),
                                            BtnKind::Primary,
                                            BtnSize::Small,
                                            Some(Icon::Check),
                                        )
                                        .clicked()
                                    {
                                        want_select = Some(provider.id.clone());
                                    }
                                    ui.add_enabled_ui(idx + 1 < len, |ui| {
                                        if ant_button(
                                            ui,
                                            palette,
                                            "",
                                            BtnKind::Text,
                                            BtnSize::Small,
                                            Some(Icon::ChevronDown),
                                        )
                                        .clicked()
                                        {
                                            want_move = Some((idx, 1));
                                        }
                                    });
                                    ui.add_enabled_ui(idx > 0, |ui| {
                                        if ant_button(
                                            ui,
                                            palette,
                                            "",
                                            BtnKind::Text,
                                            BtnSize::Small,
                                            Some(Icon::ChevronUp),
                                        )
                                        .clicked()
                                        {
                                            want_move = Some((idx, -1));
                                        }
                                    });
                                });
                            });

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    RichText::new(&provider.base_url)
                                        .monospace()
                                        .size(12.0)
                                        .color(palette.text_muted),
                                );
                                if let Some(note) =
                                    provider.note.as_deref().filter(|s| !s.is_empty())
                                {
                                    ui.label(
                                        RichText::new(format!("· {note}"))
                                            .size(12.0)
                                            .color(palette.text_muted),
                                    );
                                }
                            });

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for proto in &provider.protocols {
                                    ant_tag(
                                        ui,
                                        palette,
                                        protocol_label(proto),
                                        protocol_tag_color(proto),
                                    );
                                }
                                if let Some(def) = provider
                                    .default_model
                                    .as_deref()
                                    .filter(|s| !s.is_empty())
                                {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}: {def}",
                                            t("relay.fieldDefaultModel")
                                        ))
                                        .monospace()
                                        .size(11.5)
                                        .color(palette.text_muted),
                                    );
                                }
                            });
                        });
                }
            },
        );

        if want_add_hdr || want_add_empty {
            shared.push(UiAction::OpenRelayModal(RelayModalRequest::AddProvider));
        }
        if let Some(id) = want_edit {
            shared.push(UiAction::OpenRelayModal(RelayModalRequest::EditProvider(id)));
        }
        if let Some(id) = want_models {
            shared.push(UiAction::OpenRelayModal(RelayModalRequest::EditModels(id)));
        }
        if let Some(p) = want_latency {
            self.trigger_latency_test(&p);
        }
        if let Some(p) = want_delete {
            self.delete_target = Some(p);
        }
        if let Some(id) = want_select {
            match select_relay_provider(Some(&id)) {
                Ok(next) => {
                    let name = next
                        .providers
                        .iter()
                        .find(|p| p.id == id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    self.relay_state = next;
                    toast("success", t_fmt("relay.currentSet", &[("name", &name)]));
                }
                Err(e) => toast("error", e),
            }
        }
        if let Some((idx, delta)) = want_move {
            let mut ids: Vec<String> = self
                .relay_state
                .providers
                .iter()
                .map(|p| p.id.clone())
                .collect();
            let next_idx = (idx as isize + delta) as usize;
            if next_idx < ids.len() {
                ids.swap(idx, next_idx);
                self.relay_state = reorder_relay_providers(&ids);
            }
        }
    }

    // ============ 3. 13 客户端接入网格 ============

    fn render_clients_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let clients_loading = self.clients_loading;
        let current_provider = self.current_provider().cloned();
        let mut want_refresh = false;
        let mut clicked_target: Option<String> = None;
        let mut clear_progress = false;

        let groups: [(&str, &[&str]); 2] = [
            (
                "命令行 Agent",
                &["claudeCode", "codex", "deepseek"],
            ),
            (
                "桌面应用",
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

        ant_card_headered(
            ui,
            palette,
            &tr("proxy.clientsTitle", "一键接入客户端"),
            "",
            |ui| {
                ui.add_enabled_ui(!clients_loading, |ui| {
                    let lbl = if clients_loading {
                        tr("common.loading", "检测中…")
                    } else {
                        tr("proxy.recheck", "重新检测")
                    };
                    if ant_button(
                        ui,
                        palette,
                        &lbl,
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                    )
                    .clicked()
                    {
                        want_refresh = true;
                    }
                });
            },
            |ui| {
                ui.label(
                    RichText::new(t("relay.clientsHint"))
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.add_space(12.0);

                let avail_w = ui.available_width();
                let cols_n = ((avail_w + 10.0) / 300.0).floor().clamp(1.0, 5.0) as usize;
                let gap = 10.0;
                let tile_w = ((avail_w - gap * (cols_n.saturating_sub(1) as f32)) / cols_n as f32)
                    .max(190.0);

                for (g_idx, (g_title, targets)) in groups.iter().enumerate() {
                    if g_idx > 0 {
                        ui.add_space(14.0);
                        paint_divider(ui, palette.border);
                        ui.add_space(14.0);
                    }
                    ui.label(strong(*g_title, 13.0).color(palette.text_primary));
                    ui.add_space(8.0);

                    for (r_idx, chunk) in targets.chunks(cols_n).enumerate() {
                        if r_idx > 0 {
                            ui.add_space(gap);
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &target in chunk {
                                let meta = client_meta(target);
                                let state = self.clients.iter().find(|c| c.target == target);
                                let installed = state.is_some_and(|s| s.installed);
                                let conn = self.connections.get(target);
                                let supported = current_provider
                                    .as_ref()
                                    .is_some_and(|p| pick_relay_protocol(target, p).is_some());
                                let (badge_text, badge_color) = match conn {
                                    Some(ProxyClientConnection::Local) => {
                                        (t("relay.badgeOnLocalShort"), TagColor::Success)
                                    }
                                    Some(ProxyClientConnection::Relay { provider_id }) => {
                                        let is_cur = current_provider
                                            .as_ref()
                                            .is_some_and(|p| &p.id == provider_id);
                                        if is_cur {
                                            (t("relay.badgeOnRelayShort"), TagColor::Processing)
                                        } else {
                                            (t("relay.badgeOnOtherShort"), TagColor::Warning)
                                        }
                                    }
                                    None if !installed => {
                                        (tr("proxy.notInstalled", "未安装"), TagColor::Default)
                                    }
                                    None if current_provider.is_some() && !supported => {
                                        (t("relay.badgeUnsupportedShort"), TagColor::Error)
                                    }
                                    None => (tr("proxy.notConfigured", "未配置"), TagColor::Default),
                                };

                                if render_relay_client_tile(
                                    ui,
                                    palette,
                                    meta,
                                    installed,
                                    &badge_text,
                                    badge_color,
                                    tile_w,
                                )
                                .clicked()
                                {
                                    clicked_target = Some(target.to_string());
                                }
                            }
                        });
                    }
                }

                // Live Cursor++ install output panel driven by AppEvent::ProxyClientProgress
                if !self.progress_lines.is_empty() {
                    ui.add_space(14.0);
                    let target_lbl = self
                        .progress_target
                        .as_deref()
                        .map(|t| client_meta(t).name)
                        .unwrap_or("Cursor++");
                    ui.horizontal(|ui| {
                        ui.label(
                            strong(format!("{target_lbl} · 输出日志"), 12.5)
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
                                clear_progress = true;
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
                                .id_salt("relay_cursor_progress_scroll")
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
                }
            },
        );

        if want_refresh {
            self.trigger_load_clients();
        }
        if let Some(t) = clicked_target {
            self.client_detail_target = Some(t);
        }
        if clear_progress {
            self.progress_lines.clear();
            self.progress_target = None;
        }
    }

    // ============ 4. 请求日志卡 ============

    fn render_logs_card(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let mut want_refresh = false;
        let mut want_clear = false;

        let needle = self.log_search.trim().to_lowercase();
        let filtered: Vec<RelayLogEntry> = self
            .logs
            .iter()
            .filter(|e| match self.log_filter {
                LogFilter::All => true,
                LogFilter::Active => e.state == "pending" || e.state == "streaming",
                LogFilter::Success => e.state == "success",
                LogFilter::Error => e.state == "error",
            })
            .filter(|e| {
                if needle.is_empty() {
                    return true;
                }
                e.model.to_lowercase().contains(&needle)
                    || e.provider_name.to_lowercase().contains(&needle)
                    || e.path.to_lowercase().contains(&needle)
                    || e.client
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || e.response_model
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

        let total_cache_denom = self.stats.input_tokens + self.stats.cache_read_tokens;
        let hit_rate = if total_cache_denom > 0 {
            format!(
                "{:.1}%",
                (self.stats.cache_read_tokens as f64 / total_cache_denom as f64) * 100.0
            )
        } else {
            "-".to_string()
        };

        let log_cnt = self.logs.len().to_string();
        ant_card_headered(
            ui,
            palette,
            &tr("proxy.logsTitle", "请求日志"),
            &t_fmt("relay.logCount", &[("count", &log_cnt)]),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_enabled_ui(!self.logs.is_empty(), |ui| {
                    if ant_button(
                        ui,
                        palette,
                        &tr("proxy.clearLogs", "清空日志"),
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Trash),
                    )
                    .clicked()
                    {
                        want_clear = true;
                    }
                });
                if ant_button(
                    ui,
                    palette,
                    &tr("common.refresh", "刷新"),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Refresh),
                )
                .clicked()
                {
                    want_refresh = true;
                }
            },
            |ui| {
                // 统计栏
                let avail_w = ui.available_width();
                let cols_n: usize = if avail_w < 780.0 { 3 } else { 6 };
                let gap = 10.0;
                let cell_w =
                    ((avail_w - gap * (cols_n.saturating_sub(1) as f32)) / cols_n as f32).max(90.0);
                let stat_items = [
                    (
                        self.stats.requests.to_string(),
                        tr("proxy.statRequests", "总请求"),
                        palette.text_primary,
                    ),
                    (
                        self.stats.succeeded.to_string(),
                        tr("proxy.statSucceeded", "成功"),
                        palette.success,
                    ),
                    (
                        self.stats.failed.to_string(),
                        tr("proxy.statFailed", "失败"),
                        palette.danger,
                    ),
                    (
                        format_token_count(self.stats.input_tokens),
                        tr("proxy.statInputTokens", "输入 Tokens"),
                        palette.text_primary,
                    ),
                    (
                        format_token_count(self.stats.output_tokens),
                        tr("proxy.statOutputTokens", "输出 Tokens"),
                        palette.text_primary,
                    ),
                    (
                        hit_rate,
                        t("relay.cacheHitRate"),
                        palette.primary,
                    ),
                ];

                for (r_idx, chunk) in stat_items.chunks(cols_n).enumerate() {
                    if r_idx > 0 {
                        ui.add_space(gap);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (val, lbl, col) in chunk {
                            render_stat_box(ui, palette, cell_w, val, lbl, *col);
                        }
                    });
                }

                ui.add_space(10.0);
                ui.label(
                    RichText::new(t("relay.logsHint"))
                        .size(11.5)
                        .color(palette.text_muted),
                );
                ui.add_space(10.0);

                ui.horizontal_wrapped(|ui| {
                    let prev = self.log_search.clone();
                    let edit = egui::TextEdit::singleline(&mut self.log_search)
                        .desired_width(260.0)
                        .hint_text(tr("proxy.logSearchHint", "搜索模型 / 客户端 / 供应商 / 路径…"));
                    ui.add(edit);
                    if self.log_search != prev {
                        self.log_page = 0;
                    }
                    ui.add_space(6.0);
                    for (flt, lbl) in [
                        (LogFilter::All, tr("common.all", "全部")),
                        (LogFilter::Active, tr("proxy.filterActive", "进行中")),
                        (LogFilter::Success, tr("proxy.filterSuccess", "成功")),
                        (LogFilter::Error, tr("proxy.filterError", "失败")),
                    ] {
                        if chip_toggle(ui, palette, &lbl, self.log_filter == flt).clicked() {
                            self.log_filter = flt;
                            self.log_page = 0;
                        }
                    }
                });

                ui.add_space(10.0);
                let table_w = ui.available_width();
                let cols = compute_relay_log_cols(table_w);
                render_relay_log_header(ui, palette, &cols);

                if filtered.is_empty() {
                    ui.add_space(18.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if self.logs.is_empty() {
                                t("relay.noLogs")
                            } else {
                                tr("proxy.logNoMatch", "没有符合筛选条件的日志记录")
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
                    .id_salt("relay_logs_scroll")
                    .max_height(380.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for entry in &filtered[start..end] {
                            if render_relay_log_row(
                                ui,
                                palette,
                                entry,
                                &cols,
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
                                    &tr("common.nextPage", "下一页"),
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
                                RichText::new(format!(
                                    "{} / {}",
                                    self.log_page + 1,
                                    total_pages
                                ))
                                .size(12.0)
                                .color(palette.text_muted),
                            );
                            ui.add_enabled_ui(self.log_page > 0, |ui| {
                                if ant_button(
                                    ui,
                                    palette,
                                    &tr("common.prevPage", "上一页"),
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

        if want_refresh {
            self.logs = get_relay_logs(None);
            self.stats = get_relay_log_stats();
        }
        if want_clear {
            self.clear_logs_confirm_open = true;
        }
    }

    // ============ 弹窗 ============

    fn render_port_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.port_modal_open {
            return;
        }
        let mut open = self.port_modal_open;
        let mut want_save = false;
        let relay_count = self.connected_relay_count();

        modal_window(
            ctx,
            "relay_port_modal",
            &t("relay.changePortTitle"),
            440.0,
            &mut open,
            |ui| {
                ui.label(
                    RichText::new(t("relay.portHint"))
                        .size(12.5)
                        .color(palette.text_muted),
                );
                if relay_count > 0 {
                    ui.add_space(6.0);
                    let cnt = relay_count.to_string();
                    ui.label(
                        RichText::new(t_fmt("relay.portChangedWarn", &[("count", &cnt)]))
                            .size(12.0)
                            .color(palette.warning),
                    );
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(strong(t("relay.portLabel"), 13.0).color(palette.text_primary));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.port_buf)
                            .desired_width(140.0)
                            .font(egui::TextStyle::Monospace),
                    );
                });
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_enabled_ui(!self.server_busy, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                &tr("common.save", "保存"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                want_save = true;
                            }
                        });
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.cancel", "取消"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.port_modal_open = false;
                        }
                    });
                });
            },
        );

        if want_save {
            self.trigger_save_port();
        }
        if !open {
            self.port_modal_open = false;
        }
    }

    fn render_close_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.close_confirm_open {
            return;
        }
        let mut open = self.close_confirm_open;
        let mut want_confirm = false;

        modal_window(
            ctx,
            "relay_close_confirm_modal",
            &t("relay.closeRelay"),
            480.0,
            &mut open,
            |ui| {
                ui.label(
                    RichText::new(t("relay.closeConfirm"))
                        .size(13.0)
                        .color(palette.text_primary),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_enabled_ui(!self.server_busy, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                &tr("common.confirm", "确认"),
                                BtnKind::Danger,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                want_confirm = true;
                            }
                        });
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.cancel", "取消"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.close_confirm_open = false;
                        }
                    });
                });
            },
        );

        if want_confirm {
            self.trigger_close_and_restore_all();
        }
        if !open {
            self.close_confirm_open = false;
        }
    }

    fn render_delete_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(target) = self.delete_target.clone() else {
            return;
        };
        let mut open = true;
        let mut want_delete = false;
        let title = t_fmt("relay.deleteConfirmTitle", &[("name", &target.name)]);

        modal_window(ctx, "relay_delete_confirm_modal", &title, 460.0, &mut open, |ui| {
            ui.label(
                RichText::new(t("relay.deleteConfirmContent"))
                    .size(13.0)
                    .color(palette.text_primary),
            );
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ant_button(
                        ui,
                        palette,
                        &tr("common.delete", "删除"),
                        BtnKind::Danger,
                        BtnSize::Middle,
                        Some(Icon::Trash),
                    )
                    .clicked()
                    {
                        want_delete = true;
                    }
                    if ant_button(
                        ui,
                        palette,
                        &tr("common.cancel", "取消"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        self.delete_target = None;
                    }
                });
            });
        });

        if want_delete {
            match delete_relay_provider(&target.id) {
                Ok(next) => {
                    self.relay_state = next;
                    toast(
                        "success",
                        t_fmt("relay.providerDeleted", &[("name", &target.name)]),
                    );
                }
                Err(e) => toast("error", format!("{}: {e}", t("relay.deleteFailed"))),
            }
            self.delete_target = None;
        } else if !open {
            self.delete_target = None;
        }
    }

    fn render_clear_logs_confirm_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if !self.clear_logs_confirm_open {
            return;
        }
        let mut open = true;
        let mut want_clear = false;

        modal_window(
            ctx,
            "relay_clear_logs_confirm_modal",
            &t("relay.logsClearConfirmTitle"),
            440.0,
            &mut open,
            |ui| {
                ui.label(
                    RichText::new(t("relay.logsClearConfirmContent"))
                        .size(13.0)
                        .color(palette.text_primary),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.confirm", "确认"),
                            BtnKind::Danger,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            want_clear = true;
                        }
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.cancel", "取消"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.clear_logs_confirm_open = false;
                        }
                    });
                });
            },
        );

        if want_clear {
            clear_relay_request_logs();
            self.logs.clear();
            self.stats = RelayLogStats::default();
            self.log_page = 0;
            self.selected_log_id = None;
            self.clear_logs_confirm_open = false;
            toast("success", t("relay.logsCleared"));
        } else if !open {
            self.clear_logs_confirm_open = false;
        }
    }

    fn render_client_detail_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(target) = self.client_detail_target.clone() else {
            return;
        };
        let meta = client_meta(&target);
        let state = self.clients.iter().find(|c| c.target == target).cloned();
        let conn = self.connections.get(&target).cloned();
        let current_provider = self.current_provider().cloned();
        let supported = current_provider
            .as_ref()
            .is_some_and(|p| pick_relay_protocol(&target, p).is_some());

        let mut open = true;
        let mut want_apply: Option<RelayProvider> = None;
        let mut want_restore = false;
        let mut want_open_app = false;

        modal_window(ctx, "relay_client_detail_modal", meta.name, 620.0, &mut open, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match conn.as_ref() {
                    Some(ProxyClientConnection::Local) => {
                        ant_tag(ui, palette, &t("relay.badgeOnLocal"), TagColor::Success);
                    }
                    Some(ProxyClientConnection::Relay { provider_id }) => {
                        let p_name = self.provider_name_by_id(provider_id).unwrap_or(provider_id);
                        let lbl = t_fmt("relay.badgeOnRelay", &[("name", p_name)]);
                        ant_tag(ui, palette, &lbl, TagColor::Processing);
                    }
                    None => {
                        ant_tag(
                            ui,
                            palette,
                            &tr("proxy.notConfigured", "未配置"),
                            TagColor::Default,
                        );
                    }
                }
                if let Some(ref st) = state {
                    if !st.installed {
                        ant_tag(
                            ui,
                            palette,
                            &tr("proxy.notInstalled", "未安装"),
                            TagColor::Default,
                        );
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
                .clicked()
                {
                    let url = meta.site.to_string();
                    spawn(async move {
                        let _ = open_url(&url, None).await;
                    });
                }
            });

            if let Some(ref prov) = current_provider {
                if !supported {
                    ui.add_space(10.0);
                    let protos = format_protocols_needed(&target);
                    let msg = t_fmt(
                        "relay.needsProtocol",
                        &[
                            ("name", meta.name),
                            ("protocols", &protos),
                            ("provider", &prov.name),
                        ],
                    );
                    ant_alert(ui, palette, TagColor::Error, &msg);
                } else {
                    ui.add_space(10.0);
                    let mut confirm_text = t_fmt(
                        "relay.confirmApply",
                        &[("name", meta.name), ("provider", &prov.name)],
                    );
                    if target == "kiroIde" {
                        confirm_text.push(' ');
                        confirm_text.push_str(&t("relay.restartHintKiroIde"));
                    }
                    ant_alert(ui, palette, TagColor::Processing, &confirm_text);
                }
                if matches!(conn, Some(ProxyClientConnection::Local)) {
                    ui.add_space(8.0);
                    ant_alert(
                        ui,
                        palette,
                        TagColor::Warning,
                        &t_fmt("relay.confirmOverwriteLocal", &[("name", meta.name)]),
                    );
                }
            } else {
                ui.add_space(10.0);
                ant_alert(ui, palette, TagColor::Warning, &t("relay.selectProviderFirst"));
            }

            if let Some(ref st) = state {
                if !st.paths.is_empty() {
                    ui.add_space(10.0);
                    ui.label(strong(tr("proxy.configFiles", "配置文件"), 12.5).color(palette.text_primary));
                    ui.add_space(4.0);
                    for p in &st.paths {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(p)
                                    .monospace()
                                    .size(11.5)
                                    .color(palette.text_muted),
                            );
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
                                let _ = copy_to_clipboard(p);
                                toast("success", tr("common.copied", "已复制"));
                            }
                        });
                    }
                }
            }

            ui.add_space(14.0);
            paint_divider(ui, palette.border);
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let installed = state.as_ref().is_some_and(|s| s.installed);
                    let has_backup = state.as_ref().is_some_and(|s| s.has_backup)
                        || matches!(conn, Some(ProxyClientConnection::Relay { .. }));
                    let can_apply = !self.client_busy
                        && installed
                        && supported
                        && current_provider
                            .as_ref()
                            .is_some_and(|p| !p.models.is_empty());

                    let open_lbl = if meta.is_cli {
                        tr("proxy.openInTerminal", "打开终端运行")
                    } else if state.as_ref().and_then(|s| s.app_running) == Some(true) {
                        tr("proxy.restart", "重启")
                    } else {
                        tr("proxy.open", "打开")
                    };
                    ui.add_enabled_ui(installed && !self.client_busy, |ui| {
                        if ant_button(
                            ui,
                            palette,
                            &open_lbl,
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::ExternalLink),
                        )
                        .clicked()
                        {
                            want_open_app = true;
                        }
                    });
                    ui.add_enabled_ui(has_backup && !self.client_busy, |ui| {
                        if ant_button(
                            ui,
                            palette,
                            &tr("proxy.restore", "还原"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            want_restore = true;
                        }
                    });
                    ui.add_enabled_ui(can_apply, |ui| {
                        if ant_button(
                            ui,
                            palette,
                            &t("relay.applyCurrent"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Zap),
                        )
                        .clicked()
                        {
                            want_apply = current_provider.clone();
                        }
                    });
                });
            });
        });

        if let Some(prov) = want_apply {
            self.trigger_apply_client(target, prov);
        } else if want_restore {
            self.trigger_restore_client(target);
        } else if want_open_app {
            self.trigger_open_client(target);
        } else if !open {
            self.client_detail_target = None;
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

        let mut open = true;
        modal_window(
            ctx,
            "relay_log_detail_modal",
            &tr("proxy.requestDetail", "请求详情"),
            680.0,
            &mut open,
            |ui| {
                let rows: Vec<(String, String)> = vec![
                    (tr("proxy.colTime", "时间"), format_full_datetime(Some(entry.at))),
                    (
                        tr("proxy.colStatus", "状态"),
                        format!(
                            "{} (HTTP {})",
                            entry.state,
                            entry
                                .http_status
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "-".to_string())
                        ),
                    ),
                    (
                        t("relay.colClient"),
                        entry.client.clone().unwrap_or_else(|| "-".to_string()),
                    ),
                    (t("relay.colProvider"), entry.provider_name.clone()),
                    (
                        t("relay.colRequest"),
                        format!(
                            "{} · {} ({})",
                            protocol_label(&entry.protocol),
                            entry.path,
                            if entry.stream {
                                t("relay.streamYes")
                            } else {
                                t("relay.streamNo")
                            }
                        ),
                    ),
                    (t("relay.colModelId"), entry.model.clone()),
                    (
                        tr("proxy.upstreamModel", "响应模型"),
                        entry.response_model.clone().unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        tr("proxy.colDuration", "耗时"),
                        entry
                            .duration_ms
                            .map(|d| format!("{d}ms"))
                            .unwrap_or_else(|| "-".to_string()),
                    ),
                    (
                        t("relay.usageLabel"),
                        format!(
                            "In {} / Out {} / CacheRead {} / CacheWrite {}",
                            opt_u64(entry.input_tokens),
                            opt_u64(entry.output_tokens),
                            opt_u64(entry.cache_read_tokens),
                            opt_u64(entry.cache_write_tokens),
                        ),
                    ),
                ];

                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::ZERO)
                    .show(ui, |ui| {
                        for (idx, (k, v)) in rows.iter().enumerate() {
                            if idx > 0 {
                                paint_divider(ui, palette.border_secondary);
                            }
                            ui.horizontal_top(|ui| {
                                ui.allocate_ui(Vec2::new(112.0, 26.0), |ui| {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(k).size(12.0).color(palette.text_muted),
                                    );
                                });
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

                if entry.state == "success"
                    && entry.input_tokens.is_none()
                    && entry.output_tokens.is_none()
                {
                    ui.add_space(10.0);
                    ant_alert(ui, palette, TagColor::Warning, &t("relay.usageMissing"));
                }

                if let Some(ref err) = entry.error {
                    ui.add_space(10.0);
                    ui.label(strong(tr("proxy.errorLabel", "错误"), 12.5).color(palette.danger));
                    ui.add_space(4.0);
                    Frame::new()
                        .fill(palette.bg_code)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.label(RichText::new(err).monospace().size(12.0).color(palette.danger));
                        });
                }
            },
        );

        if !open {
            self.selected_log_id = None;
        }
    }
}

// ============ 本地绘制辅助 ============

fn opt_u64(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "-".to_string())
}

fn paint_divider(ui: &mut egui::Ui, color: Color32) {
    let w = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .line_segment([rect.left_center(), rect.right_center()], Stroke::new(1.0, color));
    }
}

fn ant_alert(ui: &mut egui::Ui, palette: &ThemePalette, color: TagColor, text: &str) {
    let (bg, border, _) = palette.tag(color);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .size(12.0)
                        .color(palette.text_primary),
                )
                .wrap(),
            );
        });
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
            paint_divider(ui, palette.border_secondary);
            Frame::new()
                .inner_margin(Margin::symmetric(20, 16))
                .show(ui, body_fn);
        });
}

fn render_stat_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    width: f32,
    value: &str,
    label: &str,
    color: Color32,
) {
    Frame::new()
        .fill(palette.bg_block)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 10))
        .show(ui, |ui| {
            ui.set_width((width - 16.0).max(60.0));
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(strong(value, 18.0).color(color));
                ui.label(RichText::new(label).size(11.5).color(palette.text_muted));
            });
        });
}

fn render_relay_client_tile(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    meta: &RelayClientMeta,
    installed: bool,
    badge_text: &str,
    badge_tag: TagColor,
    width: f32,
) -> egui::Response {
    let id = ui.make_persistent_id(("relay_client_tile", meta.target));
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());

    let border_col = if hovered {
        palette.primary
    } else if badge_tag == TagColor::Processing {
        palette.primary
    } else if badge_tag == TagColor::Success {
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
        .corner_radius(CornerRadius::same(10))
        .shadow(shadow)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width((width - 26.0).max(150.0));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    let text_col = if installed {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    };
                    ui.add(egui::Label::new(strong(meta.name, 13.5).color(text_col)).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ant_tag(ui, palette, badge_text, badge_tag);
                    });
                });
                ui.label(
                    RichText::new(meta.vendor)
                        .size(11.5)
                        .color(palette.text_muted),
                );
            });
        });

    let resp = ui.interact(inner.response.rect, id, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn compute_relay_log_cols(table_w: f32) -> [f32; 8] {
    const BASE: [f32; 8] = [132.0, 74.0, 96.0, 175.0, 145.0, 135.0, 82.0, 112.0];
    let sum: f32 = BASE.iter().sum();
    let scale = (table_w / sum).max(0.75);
    let mut out = [0.0; 8];
    for (i, &b) in BASE.iter().enumerate() {
        out[i] = b * scale;
    }
    out
}

fn render_relay_log_header(ui: &mut egui::Ui, palette: &ThemePalette, cols: &[f32; 8]) {
    let headers = [
        (tr("proxy.colTime", "时间"), Align::LEFT),
        (tr("proxy.colStatus", "状态"), Align::LEFT),
        (t("relay.colClient"), Align::LEFT),
        (t("relay.colRequest"), Align::LEFT),
        (t("relay.colModelId"), Align::LEFT),
        (tr("proxy.upstreamModel", "响应模型"), Align::LEFT),
        (tr("proxy.colDuration", "耗时"), Align::RIGHT),
        (t("relay.usageLabel"), Align::RIGHT),
    ];
    let total_w: f32 = cols.iter().sum();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 32.0), Sense::hover());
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
        let font = FontId::new(11.5, FontFamily::Name("bold".into()));
        let mut x = rect.min.x;
        for (i, (title, align)) in headers.iter().enumerate() {
            let cw = cols[i];
            let g = ui
                .painter()
                .layout_no_wrap(title.clone(), font.clone(), palette.text_muted);
            let tx = match *align {
                Align::RIGHT => x + cw - 8.0 - g.size().x,
                _ => x + 8.0,
            };
            ui.painter().galley(
                pos2(tx, rect.center().y - g.size().y * 0.5),
                g,
                palette.text_muted,
            );
            x += cw;
        }
    }
}

fn render_relay_log_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    entry: &RelayLogEntry,
    cols: &[f32; 8],
    selected: bool,
) -> egui::Response {
    let total_w: f32 = cols.iter().sum();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 34.0), Sense::click());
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
    let draw_clip = |x: f32, cw: f32, text: String, font: FontId, col: Color32, align: Align| {
        let mut job = egui::text::LayoutJob::simple_singleline(text, font, col);
        job.wrap.max_width = (cw - 14.0).max(24.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let g = p.layout_job(job);
        let tx = match align {
            Align::RIGHT => x + cw - 8.0 - g.size().x,
            _ => x + 8.0,
        };
        p.galley(pos2(tx, rect.center().y - g.size().y * 0.5), g, col);
    };

    // Time
    draw_clip(
        x,
        cols[0],
        format_log_time(entry.at),
        FontId::monospace(11.5),
        palette.text_muted,
        Align::LEFT,
    );
    x += cols[0];

    // Status
    let (st_text, st_tag) = match entry.state.as_str() {
        "success" => (
            entry
                .http_status
                .map(|c| c.to_string())
                .unwrap_or_else(|| "OK".to_string()),
            TagColor::Success,
        ),
        "error" => (
            entry
                .http_status
                .map(|c| c.to_string())
                .unwrap_or_else(|| "ERR".to_string()),
            TagColor::Error,
        ),
        "streaming" => ("…".to_string(), TagColor::Processing),
        _ => ("…".to_string(), TagColor::Default),
    };
    let (tbg, _, tfg) = palette.tag(st_tag);
    let g = p.layout_no_wrap(st_text, FontId::proportional(11.0), tfg);
    let tr = Rect::from_min_size(
        pos2(x + 8.0, rect.center().y - 10.0),
        Vec2::new(g.size().x + 12.0, 20.0),
    );
    p.rect_filled(tr, CornerRadius::same(5), tbg);
    p.galley(
        pos2(tr.center().x - g.size().x * 0.5, tr.center().y - g.size().y * 0.5),
        g,
        tfg,
    );
    x += cols[1];

    // Client
    draw_clip(
        x,
        cols[2],
        entry.client.clone().unwrap_or_else(|| "-".to_string()),
        FontId::proportional(12.0),
        palette.text_primary,
        Align::LEFT,
    );
    x += cols[2];

    // Request path / protocol
    draw_clip(
        x,
        cols[3],
        format!("{} {}", protocol_label(&entry.protocol), entry.path),
        FontId::monospace(11.0),
        palette.text_muted,
        Align::LEFT,
    );
    x += cols[3];

    // Model
    draw_clip(
        x,
        cols[4],
        entry.model.clone(),
        FontId::monospace(11.5),
        palette.text_primary,
        Align::LEFT,
    );
    x += cols[4];

    // Response model
    draw_clip(
        x,
        cols[5],
        entry.response_model.clone().unwrap_or_else(|| "-".to_string()),
        FontId::monospace(11.5),
        palette.text_muted,
        Align::LEFT,
    );
    x += cols[5];

    // Latency
    draw_clip(
        x,
        cols[6],
        entry
            .duration_ms
            .map(|d| format!("{d}ms"))
            .unwrap_or_else(|| "…".to_string()),
        FontId::monospace(11.5),
        palette.text_primary,
        Align::RIGHT,
    );
    x += cols[6];

    // Tokens
    let tok_str = match (entry.input_tokens, entry.output_tokens) {
        (Some(i), Some(o)) => format!("{} / {}", format_token_count(i), format_token_count(o)),
        (Some(i), None) => format!("{} / -", format_token_count(i)),
        (None, Some(o)) => format!("- / {}", format_token_count(o)),
        (None, None) => "-".to_string(),
    };
    draw_clip(
        x,
        cols[7],
        tok_str,
        FontId::monospace(11.0),
        palette.text_muted,
        Align::RIGHT,
    );

    resp
}
