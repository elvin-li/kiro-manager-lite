// 反代模态框集合：API 端点一览与在线调试（ProxyEndpointsModal）、多 API Key 管理与用量统计（ProxyKeysModal）
use crate::events::{repaint, toast, AppEvent};
use crate::proxy::{
    apply_proxy_config, create_proxy_key, delete_proxy_key, list_proxy_keys, proxy_key_usage,
    proxy_status, reset_proxy_key_usage, set_default_proxy_key, try_proxy_endpoint,
    update_proxy_key, ProxyTryInput, ProxyTryResult,
};
use crate::runtime::spawn;
use crate::store::get_proxy_config;
use crate::types::{
    ProxyApiKeyView, ProxyKeyStats, ProxyKeyUsage, ProxyKeyUsageRecord, ProxyStatus,
};
use crate::ui::helpers::{copy_to_clipboard, format_credits, format_full_datetime};
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{ProxyModalRequest, UiShared};
use crate::ui::widgets::{
    badge_pill, chip_toggle, line_chart, modal_window, quota_bar, stat_tile, LinePoint,
};
use chrono::{Duration as ChronoDuration, Local, NaiveDate};
use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthStyle {
    Bearer,
    Anthropic,
    Gemini,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndpointGroup {
    Api,
    Admin,
}

#[derive(Clone, Copy)]
struct EndpointSpec {
    id: &'static str,
    method: &'static str,
    path: &'static str,
    desc: &'static str,
    group: EndpointGroup,
    auth: AuthStyle,
}

const ENDPOINTS: &[EndpointSpec] = &[
    EndpointSpec {
        id: "openai",
        method: "POST",
        path: "/v1/chat/completions",
        desc: "OpenAI 兼容",
        group: EndpointGroup::Api,
        auth: AuthStyle::Bearer,
    },
    EndpointSpec {
        id: "responses",
        method: "POST",
        path: "/v1/responses",
        desc: "OpenAI Responses",
        group: EndpointGroup::Api,
        auth: AuthStyle::Bearer,
    },
    EndpointSpec {
        id: "messages",
        method: "POST",
        path: "/v1/messages",
        desc: "Claude 兼容",
        group: EndpointGroup::Api,
        auth: AuthStyle::Anthropic,
    },
    EndpointSpec {
        id: "anthropic",
        method: "POST",
        path: "/anthropic/v1/messages",
        desc: "Claude Code",
        group: EndpointGroup::Api,
        auth: AuthStyle::Anthropic,
    },
    EndpointSpec {
        id: "count",
        method: "POST",
        path: "/v1/messages/count_tokens",
        desc: "Token 计数",
        group: EndpointGroup::Api,
        auth: AuthStyle::Anthropic,
    },
    EndpointSpec {
        id: "models",
        method: "GET",
        path: "/v1/models",
        desc: "模型列表",
        group: EndpointGroup::Api,
        auth: AuthStyle::Bearer,
    },
    EndpointSpec {
        id: "gemini",
        method: "POST",
        path: "/v1beta/models/*:generateContent",
        desc: "Gemini 兼容",
        group: EndpointGroup::Api,
        auth: AuthStyle::Gemini,
    },
    EndpointSpec {
        id: "gemini-models",
        method: "GET",
        path: "/v1beta/models",
        desc: "Gemini 模型",
        group: EndpointGroup::Api,
        auth: AuthStyle::Gemini,
    },
    EndpointSpec {
        id: "health",
        method: "GET",
        path: "/health",
        desc: "健康检查",
        group: EndpointGroup::Api,
        auth: AuthStyle::None,
    },
    EndpointSpec {
        id: "admin-stats",
        method: "GET",
        path: "/admin/stats",
        desc: "详细统计",
        group: EndpointGroup::Admin,
        auth: AuthStyle::Bearer,
    },
    EndpointSpec {
        id: "admin-accounts",
        method: "GET",
        path: "/admin/accounts",
        desc: "账号列表",
        group: EndpointGroup::Admin,
        auth: AuthStyle::Bearer,
    },
    EndpointSpec {
        id: "admin-logs",
        method: "GET",
        path: "/admin/logs",
        desc: "请求日志",
        group: EndpointGroup::Admin,
        auth: AuthStyle::Bearer,
    },
];

impl EndpointSpec {
    fn request_path(self, default_model: &str) -> String {
        match self.id {
            "gemini" => format!("/v1beta/models/{default_model}:generateContent"),
            "admin-logs" => "/admin/logs?limit=20".to_string(),
            _ => self.path.to_string(),
        }
    }

    fn sample_body(self, default_model: &str) -> Option<String> {
        let val = match self.id {
            "openai" => json!({
                "model": default_model,
                "messages": [{ "role": "user", "content": "用一句话介绍你自己" }],
                "stream": false
            }),
            "responses" => json!({
                "model": default_model,
                "input": "用一句话介绍你自己",
                "stream": false
            }),
            "messages" | "anthropic" => json!({
                "model": default_model,
                "max_tokens": 1024,
                "messages": [{ "role": "user", "content": "用一句话介绍你自己" }],
                "stream": false
            }),
            "count" => json!({
                "model": default_model,
                "messages": [{ "role": "user", "content": "用一句话介绍你自己" }]
            }),
            "gemini" => json!({
                "contents": [{ "role": "user", "parts": [{ "text": "用一句话介绍你自己" }] }]
            }),
            _ => return None,
        };
        serde_json::to_string_pretty(&val).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum KeyDetailTab {
    #[default]
    Daily,
    ByModel,
    Recent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ChartMetric {
    #[default]
    Credits,
    Requests,
    Tokens,
}

#[derive(Default)]
struct ModalsAsyncInbox {
    try_result: Option<Result<ProxyTryResult, String>>,
    usage_loaded: Option<(String, ProxyKeyUsage)>,
    config_synced: Option<ProxyStatus>,
}

pub struct ProxyModalsState {
    // API 端点模态框
    endpoints_open: bool,
    selected_endpoint_id: Option<&'static str>,
    request_body: String,
    try_sending: bool,
    try_response: Option<ProxyTryResult>,
    try_error: Option<String>,

    // API Key 管理模态框
    keys_open: bool,
    keys: Vec<ProxyApiKeyView>,
    revealed_keys: std::collections::HashSet<String>,
    new_name: String,
    new_limit_buf: String,

    // Key 详情层
    detail_id: Option<String>,
    usage: Option<ProxyKeyUsage>,
    detail_tab: KeyDetailTab,
    chart_metric: ChartMetric,
    range_start_buf: String,
    range_end_buf: String,
    range_days_preset: Option<i64>,

    // Key 编辑与确认弹窗
    edit_target: Option<ProxyApiKeyView>,
    edit_name_buf: String,
    edit_limit_buf: String,
    confirm_default_target: Option<ProxyApiKeyView>,
    confirm_delete_target: Option<ProxyApiKeyView>,
    confirm_reset_usage_target: Option<ProxyApiKeyView>,

    inbox: Arc<Mutex<ModalsAsyncInbox>>,
}

impl Default for ProxyModalsState {
    fn default() -> Self {
        let (start, end) = last_n_days(7);
        Self {
            endpoints_open: false,
            selected_endpoint_id: None,
            request_body: String::new(),
            try_sending: false,
            try_response: None,
            try_error: None,
            keys_open: false,
            keys: Vec::new(),
            revealed_keys: std::collections::HashSet::new(),
            new_name: String::new(),
            new_limit_buf: String::new(),
            detail_id: None,
            usage: None,
            detail_tab: KeyDetailTab::Daily,
            chart_metric: ChartMetric::Credits,
            range_start_buf: start.format("%Y-%m-%d").to_string(),
            range_end_buf: end.format("%Y-%m-%d").to_string(),
            range_days_preset: Some(7),
            edit_target: None,
            edit_name_buf: String::new(),
            edit_limit_buf: String::new(),
            confirm_default_target: None,
            confirm_delete_target: None,
            confirm_reset_usage_target: None,
            inbox: Arc::new(Mutex::new(ModalsAsyncInbox::default())),
        }
    }
}

impl ProxyModalsState {
    pub fn open(&mut self, req: ProxyModalRequest) {
        match req {
            ProxyModalRequest::Endpoints => {
                self.endpoints_open = true;
            }
            ProxyModalRequest::Keys => {
                self.keys_open = true;
                self.reload_keys();
                if let Some(ref id) = self.detail_id.clone() {
                    self.trigger_load_usage(id);
                }
            }
        }
    }

    pub fn on_event(&mut self, event: &AppEvent) {
        if let AppEvent::ProxyStatusChanged(_) = event {
            if self.keys_open {
                self.reload_keys();
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        self.drain_inbox();
        let palette = shared.palette;

        if self.endpoints_open {
            self.render_endpoints_modal(ctx, palette);
        }
        if self.keys_open {
            self.render_keys_modal(ctx, palette);
        }
    }

    fn drain_inbox(&mut self) {
        let (try_res, usage_res, _synced) = {
            let mut g = self.inbox.lock().unwrap();
            (
                g.try_result.take(),
                g.usage_loaded.take(),
                g.config_synced.take(),
            )
        };

        if let Some(res) = try_res {
            self.try_sending = false;
            match res {
                Ok(data) => {
                    self.try_response = Some(data);
                    self.try_error = None;
                }
                Err(e) => {
                    self.try_response = None;
                    self.try_error = Some(e);
                }
            }
        }

        if let Some((id, usage)) = usage_res {
            if self.detail_id.as_deref() == Some(id.as_str()) {
                self.usage = Some(usage);
            }
        }
    }

    fn reload_keys(&mut self) {
        self.keys = list_proxy_keys();
    }

    fn trigger_load_usage(&self, id: &str) {
        let id_owned = id.to_string();
        let inbox = self.inbox.clone();
        spawn(async move {
            let u = proxy_key_usage(&id_owned);
            inbox.lock().unwrap().usage_loaded = Some((id_owned, u));
            repaint();
        });
    }

    fn sync_proxy_config_async(&self) {
        let cfg = get_proxy_config();
        let inbox = self.inbox.clone();
        spawn(async move {
            if let Ok(st) = apply_proxy_config(cfg).await {
                inbox.lock().unwrap().config_synced = Some(st);
                repaint();
            }
        });
    }

    // ============ 1. API 端点与在线调试 ============

    fn select_endpoint(&mut self, ep: EndpointSpec, default_model: &str) {
        if self.selected_endpoint_id == Some(ep.id) {
            return;
        }
        self.selected_endpoint_id = Some(ep.id);
        self.request_body = ep.sample_body(default_model).unwrap_or_default();
        self.try_response = None;
        self.try_error = None;
    }

    fn copy_curl(ep: EndpointSpec, base_url: &str, api_key: &str, default_model: &str, custom_body: Option<&str>) {
        let key = if api_key.trim().is_empty() {
            "YOUR_API_KEY"
        } else {
            api_key.trim()
        };
        let url = format!("{base_url}{}", ep.request_path(default_model));
        let mut parts = vec![format!("curl -X {} {}", ep.method, shell_quote(&url))];
        match ep.auth {
            AuthStyle::None => {}
            AuthStyle::Anthropic => {
                parts.push(format!("-H {}", shell_quote(&format!("x-api-key: {key}"))));
            }
            AuthStyle::Gemini => {
                parts.push(format!("-H {}", shell_quote(&format!("x-goog-api-key: {key}"))));
            }
            AuthStyle::Bearer => {
                parts.push(format!(
                    "-H {}",
                    shell_quote(&format!("Authorization: Bearer {key}"))
                ));
            }
        }
        if ep.method == "POST" {
            parts.push(format!("-H {}", shell_quote("Content-Type: application/json")));
            let payload = custom_body
                .map(str::to_string)
                .or_else(|| ep.sample_body(default_model))
                .unwrap_or_else(|| "{}".to_string());
            let compact = serde_json::from_str::<Value>(&payload)
                .and_then(|v| serde_json::to_string(&v))
                .unwrap_or(payload);
            parts.push(format!("-d {}", shell_quote(&compact)));
        }
        let cmd = parts.join(" \\\n  ");
        match copy_to_clipboard(&cmd) {
            Ok(()) => toast("success", "curl 命令已复制"),
            Err(e) => toast("error", e),
        }
    }

    fn send_try_request(&mut self, ep: EndpointSpec, default_model: &str, running: bool) {
        if !running {
            toast("warn", "本地反代还没启动，先打开上面的开关");
            return;
        }
        let body = if ep.method == "POST" {
            let raw = if self.request_body.trim().is_empty() {
                "{}".to_string()
            } else {
                self.request_body.clone()
            };
            if serde_json::from_str::<Value>(&raw).is_err() {
                toast("error", "请求体不是合法的 JSON");
                return;
            }
            Some(raw)
        } else {
            None
        };

        self.try_sending = true;
        self.try_response = None;
        self.try_error = None;
        let input = ProxyTryInput {
            method: ep.method.to_string(),
            path: ep.request_path(default_model),
            body,
        };
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = try_proxy_endpoint(input).await;
            inbox.lock().unwrap().try_result = Some(res);
            repaint();
        });
    }

    fn render_endpoints_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let cfg = get_proxy_config();
        let st = proxy_status();
        let base_url = format!("http://127.0.0.1:{}", cfg.port);
        let default_model = cfg.default_model.clone();
        let api_key = cfg.api_key.clone();
        let running = st.running;

        let mut open = self.endpoints_open;
        modal_window(ctx, "proxy_endpoints_modal", "🔌 API 端点", 1040.0, &mut open, |ui| {
            ui.set_min_height(520.0);
            ui.columns(2, |cols| {
                // 左栏：端点列表
                egui::ScrollArea::vertical()
                    .id_salt(egui::Id::NULL.with("proxy_endpoints_list_scroll"))
                    .max_height(520.0)
                    .show(&mut cols[0], |ui| {
                        for (group, title) in [
                            (EndpointGroup::Api, "API 端点"),
                            (EndpointGroup::Admin, "管理 API（需要 API Key）"),
                        ] {
                            ui.label(RichText::new(title).strong().size(12.5).color(palette.text_muted));
                            ui.add_space(4.0);
                            for &ep in ENDPOINTS.iter().filter(|e| e.group == group) {
                                let active = self.selected_endpoint_id == Some(ep.id);
                                let bg = if active {
                                    palette.primary_soft
                                } else {
                                    palette.bg_block
                                };
                                let border = if active {
                                    Stroke::new(1.0, palette.primary)
                                } else {
                                    Stroke::new(1.0, Color32::TRANSPARENT)
                                };
                                let mut action_clicked = false;
                                let resp = Frame::new()
                                    .fill(bg)
                                    .stroke(border)
                                    .corner_radius(CornerRadius::same(7))
                                    .inner_margin(Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let m_color = if ep.method == "GET" {
                                                palette.success
                                            } else {
                                                palette.info
                                            };
                                            badge_pill(ui, ep.method, m_color);
                                            ui.vertical(|ui| {
                                                ui.label(RichText::new(ep.path).monospace().strong().size(12.0));
                                                ui.label(RichText::new(ep.desc).size(11.0).color(palette.text_muted));
                                            });
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if ui
                                                    .add_enabled(!self.try_sending, egui::Button::new("▶").small())
                                                    .on_hover_text("模拟请求")
                                                    .clicked()
                                                {
                                                    action_clicked = true;
                                                    self.select_endpoint(ep, &default_model);
                                                    self.send_try_request(ep, &default_model, running);
                                                }
                                                if ui
                                                    .small_button("📋")
                                                    .on_hover_text("复制 curl")
                                                    .clicked()
                                                {
                                                    action_clicked = true;
                                                    let custom = if active {
                                                        Some(self.request_body.as_str())
                                                    } else {
                                                        None
                                                    };
                                                    Self::copy_curl(ep, &base_url, &api_key, &default_model, custom);
                                                }
                                            });
                                        });
                                    });
                                if !action_clicked && resp.response.interact(egui::Sense::click()).clicked() {
                                    self.select_endpoint(ep, &default_model);
                                }
                                ui.add_space(3.0);
                            }
                            ui.add_space(8.0);
                        }
                    });

                // 右栏：请求体与响应面板
                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(12))
                    .show(&mut cols[1], |ui| {
                        ui.set_min_height(500.0);
                        let Some(ep) = self
                            .selected_endpoint_id
                            .and_then(|id| ENDPOINTS.iter().find(|e| e.id == id).copied())
                        else {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new("点左侧任意端点查看请求，点 ▶ 直接发一次")
                                        .size(13.0)
                                        .color(palette.text_muted),
                                );
                            });
                            return;
                        };

                        ui.horizontal(|ui| {
                            let m_color = if ep.method == "GET" {
                                palette.success
                            } else {
                                palette.info
                            };
                            badge_pill(ui, ep.method, m_color);
                            ui.label(
                                RichText::new(format!("{base_url}{}", ep.request_path(&default_model)))
                                    .monospace()
                                    .size(12.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let send_btn = egui::Button::new(
                                    RichText::new(if self.try_sending { "发送中…" } else { "发送" })
                                        .color(Color32::WHITE),
                                )
                                .fill(palette.primary);
                                if ui.add_enabled(!self.try_sending, send_btn).clicked() {
                                    self.send_try_request(ep, &default_model, running);
                                }
                            });
                        });

                        ui.add_space(8.0);
                        if ep.method == "POST" {
                            ui.label(RichText::new("请求体").strong().size(12.5));
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt(egui::Id::NULL.with("proxy_try_req_body_scroll"))
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(&mut self.request_body)
                                            .font(egui::TextStyle::Monospace)
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(7),
                                    );
                                });
                        } else {
                            ui.label(
                                RichText::new("GET 请求没有请求体，直接发送即可。")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        }

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("响应").strong().size(12.5));
                            if let Some(ref resp) = self.try_response {
                                let st_color = if (200..300).contains(&resp.status) {
                                    palette.success
                                } else if resp.status == 429 {
                                    palette.warning
                                } else {
                                    palette.danger
                                };
                                badge_pill(
                                    ui,
                                    &format!("{} {}", resp.status, resp.status_text),
                                    st_color,
                                );
                                ui.label(
                                    RichText::new(format!("{}ms", resp.duration_ms))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );
                                if !resp.content_type.is_empty() {
                                    let ct = resp.content_type.split(';').next().unwrap_or("");
                                    ui.label(
                                        RichText::new(format!("· {ct}"))
                                            .size(11.5)
                                            .color(palette.text_muted),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("复制响应").clicked() {
                                        let _ = copy_to_clipboard(&resp.raw);
                                        toast(
                                            "success",
                                            if resp.truncated {
                                                "完整响应已复制"
                                            } else {
                                                "响应已复制"
                                            },
                                        );
                                    }
                                });
                            }
                        });

                        ui.add_space(4.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_height(180.0);
                                if self.try_sending {
                                    ui.centered_and_justified(|ui| {
                                        ui.label(RichText::new("等待响应…").color(palette.text_muted));
                                    });
                                } else if let Some(ref err) = self.try_error {
                                    ui.label(RichText::new(err).color(palette.danger).size(12.5));
                                } else if let Some(ref resp) = self.try_response {
                                    egui::ScrollArea::vertical()
                                        .id_salt(egui::Id::NULL.with("proxy_try_resp_body_scroll"))
                                        .max_height(240.0)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&resp.body).monospace().size(12.0),
                                                )
                                                .selectable(true),
                                            );
                                        });
                                } else {
                                    ui.label(RichText::new("还没有发送").size(12.0).color(palette.text_muted));
                                }
                            });

                        if self.try_response.as_ref().is_some_and(|r| r.truncated) {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("响应太长，只显示了前 100 万字符；右上角复制的是完整内容。")
                                    .size(11.0)
                                    .color(palette.text_muted),
                            );
                        }
                    });
            });
        });

        if !open {
            self.endpoints_open = false;
        }
    }

    // ============ 2. 多 API Key 管理与详情统计 ============

    fn render_keys_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let detail = self
            .detail_id
            .as_deref()
            .and_then(|id| self.keys.iter().find(|k| k.id == id).cloned());

        let title = if let Some(ref d) = detail {
            format!("🔑 {}", d.name)
        } else {
            "🔑 API Key 管理".to_string()
        };

        let mut open = self.keys_open;
        modal_window(ctx, "proxy_keys_modal", &title, 960.0, &mut open, |ui| {
            ui.set_min_height(500.0);
            if let Some(d) = detail {
                self.render_key_detail_view(ui, palette, &d);
            } else {
                self.render_key_list_view(ui, palette);
            }
        });

        if !open {
            self.keys_open = false;
        }

        self.render_key_edit_modal(ctx, palette);
        self.render_key_confirm_modals(ctx, palette);
    }

    fn render_key_list_view(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        // 新建表单
        Frame::new()
            .fill(palette.bg_block)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("名称：").size(12.5));
                    let name_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.new_name)
                            .desired_width(240.0)
                            .hint_text("例如：给 Cherry Studio 用（留空自动命名）"),
                    );
                    ui.label(RichText::new("积分额度：").size(12.5));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_limit_buf)
                            .desired_width(130.0)
                            .hint_text("不填或 0 为不限"),
                    );
                    let add_btn = egui::Button::new(
                        RichText::new("+ 添加 Key").color(Color32::WHITE),
                    )
                    .fill(palette.primary);
                    let enter_pressed =
                        name_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.add(add_btn).clicked() || enter_pressed {
                        let limit = self
                            .new_limit_buf
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(0.0);
                        let name_opt = Some(self.new_name.trim().to_string()).filter(|s| !s.is_empty());
                        let created = create_proxy_key(name_opt, Some(limit));
                        self.new_name.clear();
                        self.new_limit_buf.clear();
                        self.revealed_keys.insert(created.id.clone());
                        self.reload_keys();
                        toast("success", format!("已添加「{}」", created.name));
                    }
                });
            });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("全部 API Key（{}）", self.keys.len())).strong().size(13.5));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("⟳ 刷新").clicked() {
                    self.reload_keys();
                }
            });
        });
        ui.add_space(6.0);

        if self.keys.is_empty() {
            ui.label(RichText::new("还没有 API Key，在上面添加一个").color(palette.text_muted));
            return;
        }

        let keys_snapshot = self.keys.clone();
        egui::ScrollArea::vertical()
            .id_salt(egui::Id::NULL.with("proxy_keys_table_scroll"))
            .max_height(380.0)
            .show(ui, |ui| {
                for item in keys_snapshot {
                    let is_def = item.is_default == Some(true);
                    let revealed = self.revealed_keys.contains(&item.id);
                    Frame::new()
                        .fill(palette.bg_block)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&item.name).strong().size(13.0));
                                if is_def {
                                    badge_pill(ui, "当前使用", palette.success);
                                } else if !item.enabled {
                                    badge_pill(ui, "已停用", palette.text_muted);
                                }
                                ui.add_space(8.0);
                                let key_disp = if revealed {
                                    item.key.clone()
                                } else {
                                    mask_key_compact(&item.key)
                                };
                                ui.label(RichText::new(key_disp).monospace().size(12.0));
                                if ui.small_button(if revealed { "隐藏" } else { "显示" }).clicked() {
                                    if revealed {
                                        self.revealed_keys.remove(&item.id);
                                    } else {
                                        self.revealed_keys.insert(item.id.clone());
                                    }
                                }
                                if ui.small_button("复制").clicked() {
                                    let _ = copy_to_clipboard(&item.key);
                                    toast("success", "API Key 已复制");
                                }

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add_enabled(!is_def, egui::Button::new(RichText::new("删除").color(palette.danger)).small())
                                        .on_disabled_hover_text("当前使用的 Key 不能删除，可以在外面重新生成")
                                        .clicked()
                                    {
                                        self.confirm_delete_target = Some(item.clone());
                                    }
                                    if ui
                                        .add_enabled(
                                            !is_def && item.enabled,
                                            egui::Button::new("使用该 Key").small(),
                                        )
                                        .on_disabled_hover_text(if is_def {
                                            "正在使用这个 Key"
                                        } else {
                                            "已停用的 Key 不能使用，请先启用"
                                        })
                                        .clicked()
                                    {
                                        self.confirm_default_target = Some(item.clone());
                                    }
                                    if ui.small_button("编辑").clicked() {
                                        self.start_edit_key(&item);
                                    }
                                    if ui.small_button("统计").clicked() {
                                        self.detail_id = Some(item.id.clone());
                                        self.usage = None;
                                        self.trigger_load_usage(&item.id);
                                    }
                                    let mut enabled = item.enabled;
                                    ui.add_enabled_ui(!is_def, |ui| {
                                        if ui.checkbox(&mut enabled, "启用").changed() {
                                            match update_proxy_key(&item.id, None, None, Some(enabled)) {
                                                Ok(()) => self.reload_keys(),
                                                Err(e) => toast("error", e),
                                            }
                                        }
                                    });
                                });
                            });

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let limit_text = if item.credit_limit > 0.0 {
                                    format_credits(Some(item.credit_limit), true)
                                } else {
                                    "不限".to_string()
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "额度：{} / {limit_text}　|　请求：{} 次（失败 {}）　|　Tokens：入 {} / 出 {}",
                                        format_credits(Some(item.total.credits), true),
                                        item.total.requests,
                                        item.total.failed,
                                        compact_tokens(item.total.input_tokens),
                                        compact_tokens(item.total.output_tokens),
                                    ))
                                    .size(11.5)
                                    .color(palette.text_muted),
                                );
                            });
                            if item.credit_limit > 0.0 {
                                ui.add_space(4.0);
                                quota_bar(ui, palette, item.total.credits, item.credit_limit, 6.0);
                            }
                        });
                    ui.add_space(6.0);
                }
            });
    }

    fn render_key_detail_view(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        detail: &ProxyApiKeyView,
    ) {
        let is_def = detail.is_default == Some(true);
        let revealed = self.revealed_keys.contains(&detail.id);
        let total = self
            .usage
            .as_ref()
            .map(|u| u.total.clone())
            .unwrap_or_else(|| detail.total.clone());

        ui.horizontal(|ui| {
            if ui.button("← 返回列表").clicked() {
                self.detail_id = None;
                self.usage = None;
                return;
            }
            if is_def {
                badge_pill(ui, "当前使用", palette.success);
            } else if !detail.enabled {
                badge_pill(ui, "已停用", palette.text_muted);
            }
            ui.add_space(8.0);
            let shown = if revealed {
                detail.key.clone()
            } else {
                mask_key_compact(&detail.key)
            };
            ui.label(RichText::new(shown).monospace().size(12.0));
            if ui.small_button(if revealed { "隐藏" } else { "显示" }).clicked() {
                if revealed {
                    self.revealed_keys.remove(&detail.id);
                } else {
                    self.revealed_keys.insert(detail.id.clone());
                }
            }
            if ui.small_button("复制").clicked() {
                let _ = copy_to_clipboard(&detail.key);
                toast("success", "API Key 已复制");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        total.requests > 0,
                        egui::Button::new(RichText::new("清空统计").color(palette.danger)).small(),
                    )
                    .clicked()
                {
                    self.confirm_reset_usage_target = Some(detail.clone());
                }
                if ui.small_button("⟳ 刷新").clicked() {
                    self.trigger_load_usage(&detail.id);
                }
                if ui.small_button("编辑").clicked() {
                    self.start_edit_key(detail);
                }
            });
        });

        ui.add_space(10.0);
        let limit_str = if detail.credit_limit > 0.0 {
            format!("额度 {}", format_credits(Some(detail.credit_limit), true))
        } else {
            "额度 不限".to_string()
        };
        let failed_sub = if total.failed > 0 {
            format!("失败 {}", total.failed)
        } else {
            String::new()
        };
        ui.columns(4, |cols| {
            stat_tile(&mut cols[0], palette, "总请求", &total.requests.to_string(), &failed_sub, palette.text_primary);
            stat_tile(
                &mut cols[1],
                palette,
                "总积分",
                &format_credits(Some(total.credits), true),
                &limit_str,
                palette.primary,
            );
            stat_tile(&mut cols[2], palette, "输入 Tokens", &compact_tokens(total.input_tokens), "", palette.info);
            stat_tile(&mut cols[3], palette, "输出 Tokens", &compact_tokens(total.output_tokens), "", palette.success);
        });

        ui.add_space(10.0);
        let recent_count = self.usage.as_ref().map(|u| u.recent.len()).unwrap_or(0);
        ui.horizontal(|ui| {
            for (tab, lbl) in [
                (KeyDetailTab::Daily, "每日统计".to_string()),
                (KeyDetailTab::ByModel, "按模型".to_string()),
                (KeyDetailTab::Recent, format!("用量历史（{recent_count}）")),
            ] {
                if chip_toggle(ui, palette, &lbl, self.detail_tab == tab).clicked() {
                    self.detail_tab = tab;
                }
            }
        });
        ui.add_space(8.0);

        match self.detail_tab {
            KeyDetailTab::Daily => self.render_daily_chart_tab(ui, palette),
            KeyDetailTab::ByModel => self.render_by_model_tab(ui, palette),
            KeyDetailTab::Recent => self.render_recent_tab(ui, palette),
        }
    }

    fn render_daily_chart_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        ui.horizontal_wrapped(|ui| {
            for (m, lbl) in [
                (ChartMetric::Credits, "积分"),
                (ChartMetric::Requests, "请求"),
                (ChartMetric::Tokens, "Tokens"),
            ] {
                if chip_toggle(ui, palette, lbl, self.chart_metric == m).clicked() {
                    self.chart_metric = m;
                }
            }
            ui.add_space(12.0);
            for days in [7i64, 30, 90] {
                if chip_toggle(
                    ui,
                    palette,
                    &format!("最近 {days} 天"),
                    self.range_days_preset == Some(days),
                )
                .clicked()
                {
                    let (s, e) = last_n_days(days);
                    self.range_start_buf = s.format("%Y-%m-%d").to_string();
                    self.range_end_buf = e.format("%Y-%m-%d").to_string();
                    self.range_days_preset = Some(days);
                }
            }
            ui.label(RichText::new("起:").size(11.5).color(palette.text_muted));
            if ui
                .add(egui::TextEdit::singleline(&mut self.range_start_buf).desired_width(88.0))
                .changed()
            {
                self.range_days_preset = None;
            }
            ui.label(RichText::new("止:").size(11.5).color(palette.text_muted));
            if ui
                .add(egui::TextEdit::singleline(&mut self.range_end_buf).desired_width(88.0))
                .changed()
            {
                self.range_days_preset = None;
            }
        });

        ui.add_space(8.0);
        let Some(ref usage) = self.usage else {
            ui.label(RichText::new("加载中…").color(palette.text_muted));
            return;
        };
        if usage.by_day.is_empty() {
            line_chart(ui, palette, &[], palette.info, 210.0);
            return;
        }

        let today = Local::now().date_naive();
        let (def_start, def_end) = last_n_days(7);
        let start = NaiveDate::parse_from_str(self.range_start_buf.trim(), "%Y-%m-%d")
            .unwrap_or(def_start)
            .min(today);
        let end = NaiveDate::parse_from_str(self.range_end_buf.trim(), "%Y-%m-%d")
            .unwrap_or(def_end)
            .min(today)
            .max(start);

        let mut points = Vec::new();
        let mut cursor = start;
        let mut guard = 0usize;
        while cursor <= end && guard < 400 {
            guard += 1;
            let key = cursor.format("%Y-%m-%d").to_string();
            let stats = usage.by_day.get(&key).cloned().unwrap_or_default();
            let val = match self.chart_metric {
                ChartMetric::Credits => stats.credits,
                ChartMetric::Requests => stats.requests as f64,
                ChartMetric::Tokens => (stats.input_tokens + stats.output_tokens) as f64,
            };
            let detail = format!(
                "{key}\n请求: {}  积分: {}\nTokens: 入 {} / 出 {}",
                stats.requests,
                format_credits(Some(stats.credits), true),
                compact_tokens(stats.input_tokens),
                compact_tokens(stats.output_tokens),
            );
            points.push(LinePoint {
                label: cursor.format("%m-%d").to_string(),
                value: val,
                detail,
            });
            let Some(next) = cursor.succ_opt() else {
                break;
            };
            cursor = next;
        }

        line_chart(ui, palette, &points, palette.info, 210.0);
    }

    fn render_by_model_tab(&self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let Some(ref usage) = self.usage else {
            ui.label(RichText::new("加载中…").color(palette.text_muted));
            return;
        };
        let mut rows: Vec<(&String, &ProxyKeyStats)> = usage.by_model.iter().collect();
        rows.sort_by(|a, b| {
            b.1.credits
                .partial_cmp(&a.1.credits)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.requests.cmp(&a.1.requests))
        });

        if rows.is_empty() {
            ui.label(RichText::new("还没有用量").color(palette.text_muted));
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt(egui::Id::NULL.with("proxy_key_model_usage_scroll"))
            .max_height(240.0)
            .show(ui, |ui| {
                egui::Grid::new(egui::Id::NULL.with("proxy_key_model_usage_grid"))
                    .num_columns(6)
                    .striped(true)
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["模型", "请求", "失败", "输入 Tokens", "输出 Tokens", "积分"] {
                            ui.label(RichText::new(h).strong().size(12.0).color(palette.text_muted));
                        }
                        ui.end_row();
                        for (model, st) in rows {
                            ui.label(RichText::new(model).monospace().size(12.0));
                            ui.label(st.requests.to_string());
                            ui.label(st.failed.to_string());
                            ui.label(compact_tokens(st.input_tokens));
                            ui.label(compact_tokens(st.output_tokens));
                            ui.label(format_credits(Some(st.credits), true));
                            ui.end_row();
                        }
                    });
            });
    }

    fn render_recent_tab(&self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let Some(ref usage) = self.usage else {
            ui.label(RichText::new("加载中…").color(palette.text_muted));
            return;
        };
        if usage.recent.is_empty() {
            ui.label(RichText::new("还没有用量").color(palette.text_muted));
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt(egui::Id::NULL.with("proxy_key_recent_usage_scroll"))
            .max_height(240.0)
            .show(ui, |ui| {
                egui::Grid::new(egui::Id::NULL.with("proxy_key_recent_usage_grid"))
                    .num_columns(8)
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        for h in ["时间", "模型", "协议", "状态", "输入", "输出", "积分", "耗时"] {
                            ui.label(RichText::new(h).strong().size(12.0).color(palette.text_muted));
                        }
                        ui.end_row();
                        for rec in usage.recent.iter().take(200) {
                            Self::render_recent_row(ui, palette, rec);
                        }
                    });
            });
    }

    fn render_recent_row(ui: &mut egui::Ui, palette: &ThemePalette, rec: &ProxyKeyUsageRecord) {
        ui.label(
            RichText::new(format_full_datetime(Some(rec.at)))
                .monospace()
                .size(11.5)
                .color(palette.text_muted),
        );
        ui.label(RichText::new(&rec.model).monospace().size(11.5));
        let proto = match rec.protocol.as_str() {
            "anthropic" => "Anthropic",
            "openai" => "OpenAI",
            "responses" => "Responses",
            "gemini" => "Gemini",
            other => other,
        };
        ui.label(RichText::new(proto).size(11.5).color(palette.text_muted));
        if rec.ok {
            badge_pill(ui, "成功", palette.success);
        } else {
            badge_pill(ui, "失败", palette.danger);
        }
        ui.label(compact_tokens(rec.input_tokens));
        ui.label(compact_tokens(rec.output_tokens));
        ui.label(format_credits(Some(rec.credits), true));
        ui.label(
            RichText::new(format!("{:.1}s", rec.duration_ms as f64 / 1000.0))
                .size(11.5)
                .color(palette.text_muted),
        );
        ui.end_row();
    }

    fn start_edit_key(&mut self, key: &ProxyApiKeyView) {
        self.edit_name_buf = key.name.clone();
        self.edit_limit_buf = if key.credit_limit > 0.0 {
            format!("{:.2}", key.credit_limit)
        } else {
            String::new()
        };
        self.edit_target = Some(key.clone());
    }

    fn render_key_edit_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(target) = self.edit_target.clone() else {
            return;
        };
        let mut open = true;
        let mut close_now = false;
        modal_window(
            ctx,
            "proxy_key_edit_modal",
            &format!("编辑「{}」", target.name),
            400.0,
            &mut open,
            |ui| {
                ui.label(RichText::new("名称").strong().size(12.5));
                ui.add(
                    egui::TextEdit::singleline(&mut self.edit_name_buf)
                        .desired_width(f32::INFINITY)
                        .hint_text("例如：给 Cherry Studio 用"),
                );
                ui.add_space(8.0);
                ui.label(RichText::new("积分额度").strong().size(12.5));
                ui.add(
                    egui::TextEdit::singleline(&mut self.edit_limit_buf)
                        .desired_width(f32::INFINITY)
                        .hint_text("不填或 0 为不限"),
                );
                ui.label(
                    RichText::new("不填或填 0 表示不限；已用积分达到额度后，这个 Key 的请求返回 429")
                        .size(11.5)
                        .color(palette.text_muted),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("取消").clicked() {
                        close_now = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = egui::Button::new(RichText::new("保存").color(Color32::WHITE))
                            .fill(palette.primary);
                        if ui.add(btn).clicked() {
                            let name = self.edit_name_buf.trim().to_string();
                            if name.is_empty() {
                                toast("warn", "请填写名称");
                                return;
                            }
                            let limit = self
                                .edit_limit_buf
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .filter(|v| v.is_finite() && *v >= 0.0)
                                .unwrap_or(0.0);
                            match update_proxy_key(&target.id, Some(name), Some(limit), None) {
                                Ok(()) => {
                                    self.reload_keys();
                                    if target.is_default == Some(true) {
                                        self.sync_proxy_config_async();
                                    }
                                    close_now = true;
                                    toast("success", "已保存");
                                }
                                Err(e) => toast("error", e),
                            }
                        }
                    });
                });
            },
        );
        if !open || close_now {
            self.edit_target = None;
        }
    }

    fn render_key_confirm_modals(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        if let Some(target) = self.confirm_default_target.clone() {
            let mut open = true;
            let mut close_now = false;
            modal_window(
                ctx,
                "proxy_key_confirm_default",
                &format!("使用「{}」？", target.name),
                440.0,
                &mut open,
                |ui| {
                    ui.label(
                        "它会成为当前使用的 Key（页面上显示、一键写入客户端的就是它）；原来的 Key 转为自定义 Key「原默认 Key」，仍然可用。\n名称、额度与用量统计都跟着各自的密钥走。\n已一键写入过的客户端需要重新写入一次。",
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            close_now = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = egui::Button::new(
                                RichText::new("使用该 Key").color(Color32::WHITE),
                            )
                            .fill(palette.primary);
                            if ui.add(btn).clicked() {
                                match set_default_proxy_key(&target.id) {
                                    Ok(()) => {
                                        self.reload_keys();
                                        if self.detail_id.as_deref() == Some(target.id.as_str()) {
                                            self.detail_id = None;
                                        }
                                        self.sync_proxy_config_async();
                                        toast("success", format!("已切换为使用「{}」", target.name));
                                        close_now = true;
                                    }
                                    Err(e) => toast("error", e),
                                }
                            }
                        });
                    });
                },
            );
            if !open || close_now {
                self.confirm_default_target = None;
            }
        }

        if let Some(target) = self.confirm_delete_target.clone() {
            let mut open = true;
            let mut close_now = false;
            modal_window(
                ctx,
                "proxy_key_confirm_delete",
                &format!("删除「{}」", target.name),
                420.0,
                &mut open,
                |ui| {
                    ui.label("删除后使用这个 Key 的客户端会立即被拒绝，它的用量统计也会一起删除。");
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            close_now = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = egui::Button::new(RichText::new("删除").color(Color32::WHITE))
                                .fill(palette.danger);
                            if ui.add(btn).clicked() {
                                match delete_proxy_key(&target.id) {
                                    Ok(()) => {
                                        self.reload_keys();
                                        if self.detail_id.as_deref() == Some(target.id.as_str()) {
                                            self.detail_id = None;
                                        }
                                        toast("success", "已删除");
                                        close_now = true;
                                    }
                                    Err(e) => toast("error", e),
                                }
                            }
                        });
                    });
                },
            );
            if !open || close_now {
                self.confirm_delete_target = None;
            }
        }

        if let Some(target) = self.confirm_reset_usage_target.clone() {
            let mut open = true;
            let mut close_now = false;
            modal_window(
                ctx,
                "proxy_key_confirm_reset_usage",
                &format!("清空「{}」的用量统计？", target.name),
                420.0,
                &mut open,
                |ui| {
                    ui.label("总计、按模型、每日统计和明细都会清零；有额度的 Key 会重新从 0 开始计。");
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            close_now = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let btn = egui::Button::new(RichText::new("清空").color(Color32::WHITE))
                                .fill(palette.danger);
                            if ui.add(btn).clicked() {
                                reset_proxy_key_usage(&target.id);
                                self.reload_keys();
                                self.trigger_load_usage(&target.id);
                                toast("success", "用量统计已清空");
                                close_now = true;
                            }
                        });
                    });
                },
            );
            if !open || close_now {
                self.confirm_reset_usage_target = None;
            }
        }
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn mask_key_compact(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 10 {
        "••••••••".to_string()
    } else {
        let head: String = chars.iter().take(6).collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}••••••••{tail}")
    }
}

fn compact_tokens(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.2} 亿", n as f64 / 100_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1} 万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

fn last_n_days(n: i64) -> (NaiveDate, NaiveDate) {
    let today = Local::now().date_naive();
    let start = today - ChronoDuration::days((n - 1).max(0));
    (start, today)
}
