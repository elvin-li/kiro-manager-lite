// 反代模态框集合：API 端点一览与在线调试（ProxyEndpointsModal）、多 API Key 管理与用量统计（ProxyKeysModal）
use crate::events::{repaint, toast, AppEvent};
use crate::i18n::{t, tr};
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
use crate::ui::icons::Icon;
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{ProxyModalRequest, UiShared};
use crate::ui::widgets::{
    ant_button, ant_switch_sized, ant_tag, chip_toggle, line_chart, modal_window, quota_bar,
    strong, BtnKind, BtnSize, LinePoint, TagColor,
};
use chrono::{Duration as ChronoDuration, Local, NaiveDate};
use egui::{
    pos2, Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, RichText,
    Sense, Shadow, Stroke, Vec2,
};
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

    fn copy_curl(
        ep: EndpointSpec,
        base_url: &str,
        api_key: &str,
        default_model: &str,
        custom_body: Option<&str>,
    ) {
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
                parts.push(format!(
                    "-H {}",
                    shell_quote(&format!("x-goog-api-key: {key}"))
                ));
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
        let modal_w = (ctx.content_rect().width() - 48.0).clamp(760.0, 1140.0);
        modal_window(
            ctx,
            "proxy_endpoints_modal",
            &t("proxy.apiEndpoints"),
            modal_w,
            &mut open,
            |ui| {
            let avail_w = ui.available_width();
            let left_w = 390.0_f32.min(avail_w * 0.42);
            let right_w = (avail_w - left_w - 16.0).max(280.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;

                // 左栏：端点列表
                ui.allocate_ui_with_layout(
                    Vec2::new(left_w, 540.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        egui::ScrollArea::vertical()
                        .id_salt(egui::Id::NULL.with("proxy_endpoints_list_scroll"))
                        .max_height(540.0)
                        .show(ui, |ui| {
                            for (g_idx, (group, title)) in [
                                (EndpointGroup::Api, tr("proxy.apiEndpoints", "API 端点")),
                                (
                                    EndpointGroup::Admin,
                                    tr("proxyUi.endpointAdminTitle", "管理 API（需要 API Key）"),
                                ),
                            ]
                            .iter()
                            .enumerate()
                            {
                                if g_idx > 0 {
                                    ui.add_space(10.0);
                                }
                                ui.label(strong(title, 12.0).color(palette.text_muted));
                                ui.add_space(6.0);

                                for &ep in ENDPOINTS.iter().filter(|e| e.group == *group) {
                                    let active = self.selected_endpoint_id == Some(ep.id);
                                    let row_id = ui.make_persistent_id(("ep_row", ep.id));
                                    let hovered = ui.ctx().read_response(row_id).is_some_and(|r| r.hovered());
                                    let bg = if active || hovered {
                                        palette.bg_block
                                    } else {
                                        Color32::TRANSPARENT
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
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(8, 6))
                                        .show(ui, |ui| {
                                            ui.set_width((left_w - 22.0).max(200.0));
                                            ui.horizontal(|ui| {
                                                paint_method_badge(ui, palette, ep.method);
                                                ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing.y = 1.0;
                                                    ui.label(
                                                        RichText::new(ep.path)
                                                            .monospace()
                                                            .size(12.0)
                                                            .color(palette.text_primary),
                                                    );
                                                    ui.label(
                                                        RichText::new(ep.desc)
                                                            .size(11.0)
                                                            .color(palette.text_muted),
                                                    );
                                                });
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.x = 2.0;
                                                        ui.add_enabled_ui(!self.try_sending, |ui| {
                                                            if ant_button(
                                                                ui,
                                                                palette,
                                                                "",
                                                                BtnKind::Text,
                                                                BtnSize::Small,
                                                                Some(Icon::Zap),
                                                            )
                                                            .on_hover_text("模拟请求")
                                                            .clicked()
                                                            {
                                                                action_clicked = true;
                                                                self.select_endpoint(
                                                                    ep,
                                                                    &default_model,
                                                                );
                                                                self.send_try_request(
                                                                    ep,
                                                                    &default_model,
                                                                    running,
                                                                );
                                                            }
                                                        });
                                                        if ant_button(
                                                            ui,
                                                            palette,
                                                            "",
                                                            BtnKind::Text,
                                                            BtnSize::Small,
                                                            Some(Icon::Copy),
                                                        )
                                                        .on_hover_text("复制 curl")
                                                        .clicked()
                                                        {
                                                            action_clicked = true;
                                                            let custom = if active {
                                                                Some(self.request_body.as_str())
                                                            } else {
                                                                None
                                                            };
                                                            Self::copy_curl(
                                                                ep,
                                                                &base_url,
                                                                &api_key,
                                                                &default_model,
                                                                custom,
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    let row_click = ui.interact(
                                        resp.response.rect,
                                        row_id,
                                        Sense::click(),
                                    );
                                    if row_click.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if !action_clicked && row_click.clicked() {
                                        self.select_endpoint(ep, &default_model);
                                    }
                                    ui.add_space(2.0);
                                }
                            }
                        });
                });

                // 右栏：请求与响应面板
                ui.allocate_ui_with_layout(
                    Vec2::new(right_w, 540.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        Frame::new()
                            .fill(palette.bg_card)
                            .stroke(Stroke::new(1.0, palette.border))
                            .corner_radius(CornerRadius::same(10))
                            .shadow(Shadow::NONE)
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                        ui.set_width((right_w - 26.0).max(240.0));
                        ui.set_min_height(516.0);

                        let Some(ep) = self
                            .selected_endpoint_id
                            .and_then(|id| ENDPOINTS.iter().find(|e| e.id == id).copied())
                        else {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new("点左侧任意端点查看请求，点 ⚡ 直接发一次")
                                        .size(13.0)
                                        .color(palette.text_muted),
                                );
                            });
                            return;
                        };

                        ui.horizontal(|ui| {
                            paint_method_badge(ui, palette, ep.method);
                            ui.label(
                                RichText::new(format!(
                                    "{base_url}{}",
                                    ep.request_path(&default_model)
                                ))
                                .monospace()
                                .size(12.0)
                                .color(palette.text_primary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add_enabled_ui(!self.try_sending, |ui| {
                                    let lbl = if self.try_sending { "发送中…" } else { "发送" };
                                    if ant_button(
                                        ui,
                                        palette,
                                        lbl,
                                        BtnKind::Primary,
                                        BtnSize::Small,
                                        Some(Icon::Zap),
                                    )
                                    .clicked()
                                    {
                                        self.send_try_request(ep, &default_model, running);
                                    }
                                });
                            });
                        });

                        ui.add_space(12.0);
                        if ep.method == "POST" {
                            ui.label(strong("请求体", 12.0).color(palette.text_primary));
                            ui.add_space(6.0);
                            Frame::new()
                                .fill(palette.bg_card)
                                .stroke(Stroke::new(1.0, palette.border_control))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .id_salt(egui::Id::NULL.with("proxy_try_req_body_scroll"))
                                        .max_height(170.0)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::TextEdit::multiline(&mut self.request_body)
                                                    .frame(Frame::NONE)
                                                    .font(egui::TextStyle::Monospace)
                                                    .desired_width(f32::INFINITY)
                                                    .desired_rows(7),
                                            );
                                        });
                                });
                        } else {
                            ui.label(
                                RichText::new("GET 请求没有请求体，直接发送即可。")
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        }

                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.label(strong("响应", 12.0).color(palette.text_primary));
                            if let Some(ref resp) = self.try_response {
                                let st_tag = if (200..300).contains(&resp.status) {
                                    TagColor::Success
                                } else if resp.status == 429 {
                                    TagColor::Warning
                                } else {
                                    TagColor::Error
                                };
                                ant_tag(
                                    ui,
                                    palette,
                                    &format!("{} {}", resp.status, resp.status_text),
                                    st_tag,
                                );
                                ui.label(
                                    RichText::new(format!("{}ms", resp.duration_ms))
                                        .size(12.0)
                                        .color(palette.text_muted),
                                );
                                if !resp.content_type.is_empty() {
                                    let ct = resp.content_type.split(';').next().unwrap_or("");
                                    ui.label(
                                        RichText::new(format!("· {ct}"))
                                            .size(12.0)
                                            .color(palette.text_muted),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ant_button(
                                        ui,
                                        palette,
                                        "",
                                        BtnKind::Text,
                                        BtnSize::Small,
                                        Some(Icon::Copy),
                                    )
                                    .on_hover_text("复制响应")
                                    .clicked()
                                    {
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

                        ui.add_space(6.0);
                        Frame::new()
                            .fill(palette.bg_code)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_min_height(200.0);
                                ui.set_width(ui.available_width());
                                if self.try_sending {
                                    ui.centered_and_justified(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(
                                                RichText::new("等待响应…")
                                                    .size(13.0)
                                                    .color(palette.text_muted),
                                            );
                                        });
                                    });
                                } else if let Some(ref err) = self.try_error {
                                    let (bg, border, _) = palette.tag(TagColor::Error);
                                    Frame::new()
                                        .fill(bg)
                                        .stroke(Stroke::new(1.0, border))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(err)
                                                    .size(12.5)
                                                    .color(palette.text_primary),
                                            );
                                        });
                                } else if let Some(ref resp) = self.try_response {
                                    egui::ScrollArea::vertical()
                                        .id_salt(egui::Id::NULL.with("proxy_try_resp_body_scroll"))
                                        .max_height(240.0)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&resp.body)
                                                        .monospace()
                                                        .size(12.0)
                                                        .color(palette.text_primary),
                                                )
                                                .selectable(true)
                                                .wrap(),
                                            );
                                        });
                                } else {
                                    ui.label(
                                        RichText::new("还没有发送")
                                            .size(12.0)
                                            .color(palette.text_muted),
                                    );
                                }
                            });

                        if self.try_response.as_ref().is_some_and(|r| r.truncated) {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("响应太长，只显示了前 100 万字符；右上角复制的是完整内容。")
                                    .size(11.0)
                                    .color(palette.text_muted),
                            );
                        }
                            });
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
            d.name.clone()
        } else {
            "API Key 管理".to_string()
        };

        let mut open = self.keys_open;
        let modal_w = (ctx.content_rect().width() - 48.0).clamp(760.0, 1080.0);
        modal_window(ctx, "proxy_keys_modal", &title, modal_w, &mut open, |ui| {
            ui.set_min_height(520.0);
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
        // 顶部新建表单 (3 列对齐)
        let avail_w = ui.available_width();
        let name_w = (avail_w * 0.44).max(200.0);
        let limit_w = (avail_w * 0.26).max(130.0);
        let btn_w = (avail_w - name_w - limit_w - 24.0).max(110.0);

        let mut enter_pressed = false;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.allocate_ui(Vec2::new(name_w, 56.0), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new("名称").size(13.0).color(palette.text_primary));
                    let resp = ant_input_box(
                        ui,
                        palette,
                        &mut self.new_name,
                        name_w,
                        "例如：给 Cherry Studio 用（留空自动命名）",
                    );
                    enter_pressed =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                });
            });

            ui.allocate_ui(Vec2::new(limit_w, 56.0), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new("积分额度").size(13.0).color(palette.text_primary));
                    ant_input_box(
                        ui,
                        palette,
                        &mut self.new_limit_buf,
                        limit_w,
                        "不填或 0 为不限",
                    );
                });
            });

            ui.allocate_ui(Vec2::new(btn_w, 56.0), |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new(" ").size(13.0));
                    if ant_button(
                        ui,
                        palette,
                        "添加 Key",
                        BtnKind::Primary,
                        BtnSize::Middle,
                        Some(Icon::Plus),
                    )
                    .clicked()
                        || enter_pressed
                    {
                        let limit = self
                            .new_limit_buf
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(0.0);
                        let name_opt =
                            Some(self.new_name.trim().to_string()).filter(|s| !s.is_empty());
                        let created = create_proxy_key(name_opt, Some(limit));
                        self.new_name.clear();
                        self.new_limit_buf.clear();
                        self.revealed_keys.insert(created.id.clone());
                        self.reload_keys();
                        toast("success", format!("已添加「{}」", created.name));
                    }
                });
            });
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(
                strong(format!("全部 API Key（{}）", self.keys.len()), 14.0)
                    .color(palette.text_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ant_button(
                    ui,
                    palette,
                    "刷新",
                    BtnKind::Text,
                    BtnSize::Small,
                    Some(Icon::Refresh),
                )
                .clicked()
                {
                    self.reload_keys();
                }
            });
        });
        ui.add_space(8.0);

        // 边框表格容器 (.table-area)
        Frame::new()
            .fill(palette.bg_card)
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::ZERO)
            .show(ui, |ui| {
                let table_w = ui.available_width();
                let cols = compute_keys_col_widths(table_w);

                // 表头
                render_table_header(
                    ui,
                    palette,
                    &cols,
                    &[
                        ("名称", Align::LEFT),
                        ("API Key", Align::LEFT),
                        ("额度", Align::LEFT),
                        ("请求", Align::RIGHT),
                        ("启用", Align::Center),
                        ("操作", Align::Center),
                    ],
                );

                if self.keys.is_empty() {
                    ui.add_space(32.0);
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("还没有 API Key，在上面添加一个")
                                .size(13.0)
                                .color(palette.text_muted),
                        );
                    });
                    ui.add_space(32.0);
                    return;
                }

                let keys_snapshot = self.keys.clone();
                egui::ScrollArea::vertical()
                    .id_salt(egui::Id::NULL.with("proxy_keys_table_scroll"))
                    .max_height(380.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (idx, item) in keys_snapshot.iter().enumerate() {
                            if idx > 0 {
                                paint_hairline_divider(ui, palette.border_secondary);
                            }
                            self.render_key_table_row(ui, palette, item, &cols);
                        }
                    });
            });
    }

    fn render_key_table_row(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        item: &ProxyApiKeyView,
        cols: &[f32; 6],
    ) {
        let is_def = item.is_default == Some(true);
        let revealed = self.revealed_keys.contains(&item.id);
        let row_h = if item.credit_limit > 0.0 { 44.0 } else { 38.0 };

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;

            // 0: 名称
            ui.allocate_ui_with_layout(
                Vec2::new(cols[0], row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(10.0);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add(
                        egui::Label::new(strong(&item.name, 13.0).color(palette.text_primary))
                            .truncate(),
                    );
                    if is_def {
                        ant_tag(ui, palette, "当前使用", TagColor::Success);
                    } else if !item.enabled {
                        ant_tag(ui, palette, "已停用", TagColor::Default);
                    }
                },
            );

            // 1: API Key
            ui.allocate_ui_with_layout(
                Vec2::new(cols[1], row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let key_disp = if revealed {
                        item.key.clone()
                    } else {
                        mask_key_compact(&item.key)
                    };
                    ui.label(
                        RichText::new(key_disp)
                            .monospace()
                            .size(12.0)
                            .color(palette.text_primary),
                    );
                    if ant_link(ui, palette, if revealed { "隐藏" } else { "显示" }, 11.5, true)
                        .clicked()
                    {
                        if revealed {
                            self.revealed_keys.remove(&item.id);
                        } else {
                            self.revealed_keys.insert(item.id.clone());
                        }
                    }
                    if ant_button(
                        ui,
                        palette,
                        "",
                        BtnKind::Text,
                        BtnSize::Small,
                        Some(Icon::Copy),
                    )
                    .on_hover_text("复制 Key")
                    .clicked()
                    {
                        let _ = copy_to_clipboard(&item.key);
                        toast("success", "API Key 已复制");
                    }
                },
            );

            // 2: 额度
            ui.allocate_ui_with_layout(
                Vec2::new(cols[2], row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        let limit_text = if item.credit_limit > 0.0 {
                            format_credits(Some(item.credit_limit), true)
                        } else {
                            "不限".to_string()
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            ui.label(
                                RichText::new(format_credits(Some(item.total.credits), true))
                                    .size(12.0)
                                    .color(palette.text_primary),
                            );
                            ui.label(
                                RichText::new(format!("/ {limit_text}"))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        });
                        if item.credit_limit > 0.0 {
                            ui.allocate_ui(Vec2::new((cols[2] - 18.0).max(60.0), 5.0), |ui| {
                                quota_bar(ui, palette, item.total.credits, item.credit_limit, 4.0);
                            });
                        }
                    });
                },
            );

            // 3: 请求 (right)
            ui.allocate_ui_with_layout(
                Vec2::new(cols[3], row_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(item.total.requests.to_string())
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                },
            );

            // 4: 启用 (switch)
            ui.allocate_ui_with_layout(
                Vec2::new(cols[4], row_h),
                Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    let mut enabled = item.enabled;
                    ui.add_enabled_ui(!is_def, |ui| {
                        if ant_switch_sized(ui, palette, &mut enabled, BtnSize::Small).changed() {
                            match update_proxy_key(&item.id, None, None, Some(enabled)) {
                                Ok(()) => self.reload_keys(),
                                Err(e) => toast("error", e),
                            }
                        }
                    });
                },
            );

            // 5: 操作
            ui.allocate_ui_with_layout(
                Vec2::new(cols[5], row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if ant_link(ui, palette, "统计", 12.5, true).clicked() {
                        self.detail_id = Some(item.id.clone());
                        self.usage = None;
                        self.trigger_load_usage(&item.id);
                    }
                    if ant_link(ui, palette, "编辑", 12.5, true).clicked() {
                        self.start_edit_key(item);
                    }
                    let use_tip = if is_def {
                        "正在使用这个 Key"
                    } else if !item.enabled {
                        "已停用的 Key 不能使用，请先启用"
                    } else {
                        ""
                    };
                    let r_use = ant_link(ui, palette, "使用该 Key", 12.5, !is_def && item.enabled);
                    let r_use = if !use_tip.is_empty() {
                        r_use.on_hover_text(use_tip)
                    } else {
                        r_use
                    };
                    if r_use.clicked() && !is_def && item.enabled {
                        self.confirm_default_target = Some(item.clone());
                    }
                    let r_del = ant_danger_link(ui, palette, "删除", 12.5, !is_def);
                    let r_del = if is_def {
                        r_del.on_hover_text("当前使用的 Key 不能删除，可以在外面重新生成")
                    } else {
                        r_del
                    };
                    if r_del.clicked() && !is_def {
                        self.confirm_delete_target = Some(item.clone());
                    }
                },
            );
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

        // 顶部状态条 (.detail-top)
        Frame::new()
            .fill(palette.bg_block)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ant_button(
                        ui,
                        palette,
                        "返回",
                        BtnKind::Text,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        self.detail_id = None;
                        self.usage = None;
                        return;
                    }
                    if is_def {
                        ant_tag(ui, palette, "当前使用", TagColor::Success);
                    } else if !detail.enabled {
                        ant_tag(ui, palette, "已停用", TagColor::Default);
                    }
                    ui.add_space(6.0);
                    let shown = if revealed {
                        detail.key.clone()
                    } else {
                        mask_key_compact(&detail.key)
                    };
                    ui.label(
                        RichText::new(shown)
                            .monospace()
                            .size(12.5)
                            .color(palette.text_primary),
                    );
                    if ant_link(ui, palette, if revealed { "隐藏" } else { "显示" }, 12.0, true)
                        .clicked()
                    {
                        if revealed {
                            self.revealed_keys.remove(&detail.id);
                        } else {
                            self.revealed_keys.insert(detail.id.clone());
                        }
                    }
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
                        let _ = copy_to_clipboard(&detail.key);
                        toast("success", "API Key 已复制");
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_enabled_ui(total.requests > 0, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                "清空统计",
                                BtnKind::Danger,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                self.confirm_reset_usage_target = Some(detail.clone());
                            }
                        });
                        if ant_button(
                            ui,
                            palette,
                            "",
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.trigger_load_usage(&detail.id);
                        }
                        if ant_button(
                            ui,
                            palette,
                            "编辑",
                            BtnKind::Default,
                            BtnSize::Small,
                            None,
                        )
                        .clicked()
                        {
                            self.start_edit_key(detail);
                        }
                    });
                });
            });

        ui.add_space(12.0);
        // 4 列统计卡 (.stat-cards)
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

        let avail_w = ui.available_width();
        let card_w = ((avail_w - 30.0) / 4.0).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            render_key_stat_card(
                ui,
                palette,
                card_w,
                "总请求",
                &total.requests.to_string(),
                &failed_sub,
                total.failed > 0,
            );
            render_key_stat_card(
                ui,
                palette,
                card_w,
                "总积分",
                &format_credits(Some(total.credits), true),
                &limit_str,
                false,
            );
            render_key_stat_card(
                ui,
                palette,
                card_w,
                "输入 tokens",
                &compact_tokens(total.input_tokens),
                "",
                false,
            );
            render_key_stat_card(
                ui,
                palette,
                card_w,
                "输出 tokens",
                &compact_tokens(total.output_tokens),
                "",
                false,
            );
        });

        ui.add_space(12.0);
        // Ant Tabs
        let recent_count = self.usage.as_ref().map(|u| u.recent.len()).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (tab, lbl) in [
                (KeyDetailTab::Daily, "每日统计".to_string()),
                (KeyDetailTab::ByModel, "按模型".to_string()),
                (KeyDetailTab::Recent, format!("用量历史（{recent_count}）")),
            ] {
                if render_ant_tab(ui, palette, &lbl, self.detail_tab == tab).clicked() {
                    self.detail_tab = tab;
                }
            }
        });
        paint_hairline_divider(ui, palette.border_secondary);
        ui.add_space(10.0);

        match self.detail_tab {
            KeyDetailTab::Daily => self.render_daily_chart_tab(ui, palette),
            KeyDetailTab::ByModel => self.render_by_model_tab(ui, palette),
            KeyDetailTab::Recent => self.render_recent_tab(ui, palette),
        }
    }

    fn render_daily_chart_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        ui.horizontal_wrapped(|ui| {
            if let Some(m) = render_ant_segmented(
                ui,
                palette,
                &[
                    (ChartMetric::Credits, "积分"),
                    (ChartMetric::Requests, "请求"),
                    (ChartMetric::Tokens, "Tokens"),
                ],
                self.chart_metric,
            ) {
                self.chart_metric = m;
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ant_input_box(ui, palette, &mut self.range_end_buf, 98.0, "YYYY-MM-DD").changed()
                {
                    self.range_days_preset = None;
                }
                ui.label(RichText::new("至").size(12.0).color(palette.text_muted));
                if ant_input_box(ui, palette, &mut self.range_start_buf, 98.0, "YYYY-MM-DD")
                    .changed()
                {
                    self.range_days_preset = None;
                }
                for days in [90i64, 30, 7] {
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
            });
        });

        ui.add_space(10.0);
        let Some(ref usage) = self.usage else {
            ui.label(RichText::new("加载中…").color(palette.text_muted));
            return;
        };
        if usage.by_day.is_empty() {
            line_chart(ui, palette, &[], palette.info, 220.0);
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

        line_chart(ui, palette, &points, palette.info, 220.0);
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

        let table_w = ui.available_width();
        let cols = [
            (table_w - 460.0).max(160.0),
            80.0,
            70.0,
            110.0,
            110.0,
            90.0,
        ];
        render_table_header(
            ui,
            palette,
            &cols,
            &[
                ("模型", Align::LEFT),
                ("请求", Align::RIGHT),
                ("失败", Align::RIGHT),
                ("输入 tokens", Align::RIGHT),
                ("输出 tokens", Align::RIGHT),
                ("积分", Align::RIGHT),
            ],
        );

        if rows.is_empty() {
            ui.add_space(24.0);
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(tr("proxyUi.noUsage", "还没有用量")).color(palette.text_muted),
                );
            });
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt(egui::Id::NULL.with("proxy_key_model_usage_scroll"))
            .max_height(240.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (idx, (model, st)) in rows.iter().enumerate() {
                    if idx > 0 {
                        paint_hairline_divider(ui, palette.border_secondary);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        cell_text(ui, cols[0], Align::LEFT, model, true, palette.text_primary);
                        cell_text(ui, cols[1], Align::RIGHT, &st.requests.to_string(), false, palette.text_primary);
                        cell_text(ui, cols[2], Align::RIGHT, &st.failed.to_string(), false, palette.text_primary);
                        cell_text(ui, cols[3], Align::RIGHT, &compact_tokens(st.input_tokens), false, palette.text_primary);
                        cell_text(ui, cols[4], Align::RIGHT, &compact_tokens(st.output_tokens), false, palette.text_primary);
                        cell_text(ui, cols[5], Align::RIGHT, &format_credits(Some(st.credits), true), false, palette.text_primary);
                    });
                }
            });
    }

    fn render_recent_tab(&self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let Some(ref usage) = self.usage else {
            ui.label(RichText::new("加载中…").color(palette.text_muted));
            return;
        };

        let table_w = ui.available_width();
        let cols = [
            144.0,
            (table_w - 638.0).max(120.0),
            92.0,
            66.0,
            84.0,
            84.0,
            84.0,
            84.0,
        ];
        render_table_header(
            ui,
            palette,
            &cols,
            &[
                (&tr("proxy.colTime", "时间"), Align::LEFT),
                (&tr("proxyUi.model", "模型"), Align::LEFT),
                (&tr("proxyUi.protocol", "协议"), Align::LEFT),
                (&tr("proxy.colStatus", "状态"), Align::LEFT),
                (&tr("proxy.colInput", "输入"), Align::RIGHT),
                (&tr("proxy.colOutput", "输出"), Align::RIGHT),
                (&tr("proxyUi.credits", "积分"), Align::RIGHT),
                (&tr("proxy.colDuration", "耗时"), Align::RIGHT),
            ],
        );

        if usage.recent.is_empty() {
            ui.add_space(24.0);
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(tr("proxyUi.noUsage", "还没有用量")).color(palette.text_muted),
                );
            });
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt(egui::Id::NULL.with("proxy_key_recent_usage_scroll"))
            .max_height(240.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (idx, rec) in usage.recent.iter().take(200).enumerate() {
                    if idx > 0 {
                        paint_hairline_divider(ui, palette.border_secondary);
                    }
                    Self::render_recent_row(ui, palette, rec, &cols);
                }
            });
    }

    fn render_recent_row(
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        rec: &ProxyKeyUsageRecord,
        cols: &[f32; 8],
    ) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            cell_text(
                ui,
                cols[0],
                Align::LEFT,
                &format_full_datetime(Some(rec.at)),
                true,
                palette.text_muted,
            );
            cell_text(ui, cols[1], Align::LEFT, &rec.model, true, palette.text_primary);
            let proto = match rec.protocol.as_str() {
                "anthropic" => "Anthropic",
                "openai" => "OpenAI",
                "responses" => "Responses",
                "gemini" => "Gemini",
                other => other,
            };
            cell_text(ui, cols[2], Align::LEFT, proto, false, palette.text_muted);
            ui.allocate_ui_with_layout(
                Vec2::new(cols[3], 32.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(6.0);
                    ant_tag(
                        ui,
                        palette,
                        if rec.ok { "成功" } else { "失败" },
                        if rec.ok {
                            TagColor::Success
                        } else {
                            TagColor::Error
                        },
                    );
                },
            );
            cell_text(
                ui,
                cols[4],
                Align::RIGHT,
                &compact_tokens(rec.input_tokens),
                false,
                palette.text_primary,
            );
            cell_text(
                ui,
                cols[5],
                Align::RIGHT,
                &compact_tokens(rec.output_tokens),
                false,
                palette.text_primary,
            );
            cell_text(
                ui,
                cols[6],
                Align::RIGHT,
                &format_credits(Some(rec.credits), true),
                false,
                palette.text_primary,
            );
            cell_text(
                ui,
                cols[7],
                Align::RIGHT,
                &format!("{:.1}s", rec.duration_ms as f64 / 1000.0),
                false,
                palette.text_muted,
            );
        });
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
            420.0,
            &mut open,
            |ui| {
                ui.label(strong("名称", 13.0).color(palette.text_primary));
                ui.add_space(4.0);
                ant_input_box(
                    ui,
                    palette,
                    &mut self.edit_name_buf,
                    ui.available_width(),
                    "例如：给 Cherry Studio 用",
                );
                ui.add_space(10.0);
                ui.label(strong("积分额度", 13.0).color(palette.text_primary));
                ui.add_space(4.0);
                ant_input_box(
                    ui,
                    palette,
                    &mut self.edit_limit_buf,
                    ui.available_width(),
                    "不填或 0 为不限",
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("不填或填 0 表示不限；已用积分达到额度后，这个 Key 的请求返回 429")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(ui, palette, "保存", BtnKind::Primary, BtnSize::Middle, None)
                            .clicked()
                        {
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
                        if ant_button(ui, palette, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            close_now = true;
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
                        RichText::new("它会成为当前使用的 Key（页面上显示、一键写入客户端的就是它）；原来的 Key 转为自定义 Key「原默认 Key」，仍然可用。\n名称、额度与用量统计都跟着各自的密钥走。\n已一键写入过的客户端需要重新写入一次。")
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
                                "使用该 Key",
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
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
                    ui.label(
                        RichText::new("删除后使用这个 Key 的客户端会立即被拒绝，它的用量统计也会一起删除。")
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
                                "删除",
                                BtnKind::Danger,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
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
                    ui.label(
                        RichText::new("总计、按模型、每日统计和明细都会清零；有额度的 Key 会重新从 0 开始计。")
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
                                "清空",
                                BtnKind::Danger,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                reset_proxy_key_usage(&target.id);
                                self.reload_keys();
                                self.trigger_load_usage(&target.id);
                                toast("success", "用量统计已清空");
                                close_now = true;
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
                },
            );
            if !open || close_now {
                self.confirm_reset_usage_target = None;
            }
        }
    }
}

// ============ 本地 Ant Design 控件辅助 ============

fn paint_hairline_divider(ui: &mut egui::Ui, color: Color32) {
    let w = ui.available_width().max(1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .line_segment([rect.left_center(), rect.right_center()], Stroke::new(1.0, color));
    }
}

fn paint_method_badge(ui: &mut egui::Ui, palette: &ThemePalette, method: &str) {
    let (bg, _, fg) = if method == "GET" {
        palette.tag(TagColor::Success)
    } else {
        palette.tag(TagColor::Processing)
    };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(42.0, 20.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), bg);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            method,
            FontId::new(10.5, FontFamily::Monospace),
            fg,
        );
    }
}

fn ant_input_box(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    buf: &mut String,
    width: f32,
    hint: &str,
) -> egui::Response {
    let mut inner: Option<egui::Response> = None;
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
            inner = Some(r);
        });
    inner.unwrap()
}

fn ant_link(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    size: f32,
    enabled: bool,
) -> egui::Response {
    ant_link_with_color(
        ui,
        palette,
        label,
        size,
        enabled,
        palette.primary,
        palette.primary_hover,
    )
}

fn ant_danger_link(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    size: f32,
    enabled: bool,
) -> egui::Response {
    ant_link_with_color(
        ui,
        palette,
        label,
        size,
        enabled,
        palette.danger,
        palette.danger,
    )
}

fn ant_link_with_color(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    size: f32,
    enabled: bool,
    normal_col: Color32,
    hover_col: Color32,
) -> egui::Response {
    let font = FontId::proportional(size);
    let fg = if enabled {
        normal_col
    } else {
        palette.text_disabled
    };
    let g = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
    let sz = g.size();
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(sz.x, sz.y.max(20.0)), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let col = if !enabled {
            palette.text_disabled
        } else if resp.hovered() {
            hover_col
        } else {
            normal_col
        };
        let g = ui.painter().layout_no_wrap(label.to_string(), font, col);
        ui.painter().galley(
            pos2(rect.min.x, rect.center().y - g.size().y * 0.5),
            g,
            col,
        );
    }
    resp
}

fn render_key_stat_card(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    width: f32,
    label: &str,
    value: &str,
    sub: &str,
    sub_bad: bool,
) {
    Frame::new()
        .fill(palette.bg_card)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(CornerRadius::same(10))
        .shadow(Shadow::NONE)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width((width - 26.0).max(80.0));
            ui.set_min_height(58.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(label).size(12.0).color(palette.text_muted));
                ui.label(strong(value, 20.0).color(palette.text_primary));
                if !sub.is_empty() {
                    ui.label(
                        RichText::new(sub)
                            .size(11.0)
                            .color(if sub_bad { palette.danger } else { palette.text_muted }),
                    );
                }
            });
        });
}

fn render_ant_tab(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    active: bool,
) -> egui::Response {
    let font = if active {
        FontId::new(13.5, FontFamily::Name("bold".into()))
    } else {
        FontId::proportional(13.5)
    };
    let fg = if active {
        palette.primary
    } else {
        palette.text_primary
    };
    let g = ui.painter().layout_no_wrap(label.to_string(), font.clone(), fg);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 4.0, 32.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let draw_fg = if active || resp.hovered() {
            palette.primary
        } else {
            palette.text_primary
        };
        let g = ui.painter().layout_no_wrap(label.to_string(), font, draw_fg);
        ui.painter().galley(
            pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5),
            g,
            draw_fg,
        );
        if active {
            ui.painter().line_segment(
                [
                    pos2(rect.min.x, rect.max.y - 1.0),
                    pos2(rect.max.x, rect.max.y - 1.0),
                ],
                Stroke::new(2.0, palette.primary),
            );
        }
    }
    resp
}

fn render_ant_segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    options: &[(T, &str)],
    current: T,
) -> Option<T> {
    let mut picked = None;
    Frame::new()
        .fill(palette.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for &(val, lbl) in options {
                    let active = val == current;
                    let font = FontId::proportional(12.5);
                    let fg = if active {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    };
                    let g = ui.painter().layout_no_wrap(lbl.to_string(), font.clone(), fg);
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(g.size().x + 20.0, 24.0), Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if ui.is_rect_visible(rect) {
                        if active {
                            ui.painter().rect(
                                rect,
                                CornerRadius::same(6),
                                palette.bg_card,
                                Stroke::new(1.0, palette.border),
                                egui::StrokeKind::Inside,
                            );
                        }
                        ui.painter().galley(
                            pos2(
                                rect.center().x - g.size().x * 0.5,
                                rect.center().y - g.size().y * 0.5,
                            ),
                            g,
                            fg,
                        );
                    }
                    if resp.clicked() && !active {
                        picked = Some(val);
                    }
                }
            });
        });
    picked
}

fn compute_keys_col_widths(table_w: f32) -> [f32; 6] {
    // 名称 | API Key | 额度 | 请求 | 启用 | 操作
    let fixed_other = 140.0 + 68.0 + 62.0 + 210.0;
    let flex = (table_w - fixed_other).max(300.0);
    let name_w = (flex * 0.44).clamp(150.0, 240.0);
    let key_w = (flex - name_w).max(150.0);
    [name_w, key_w, 140.0, 68.0, 62.0, 210.0]
}

fn render_table_header(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    cols: &[f32],
    headers: &[(&str, Align)],
) {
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
                Align::Center => x + (cw - g.size().x) * 0.5,
                _ => x + 8.0,
            };
            ui.painter()
                .galley(pos2(tx, rect.center().y - g.size().y * 0.5), g, palette.text_muted);
            x += cw;
        }
    }
}

fn cell_text(
    ui: &mut egui::Ui,
    width: f32,
    align: Align,
    text: &str,
    mono: bool,
    color: Color32,
) {
    let layout = match align {
        Align::RIGHT => Layout::right_to_left(Align::Center),
        Align::Center => Layout::centered_and_justified(egui::Direction::LeftToRight),
        _ => Layout::left_to_right(Align::Center),
    };
    ui.allocate_ui_with_layout(Vec2::new(width, 32.0), layout, |ui| {
        if align != Align::Center {
            ui.add_space(8.0);
        }
        let rich = if mono {
            RichText::new(text).monospace().size(12.0).color(color)
        } else {
            RichText::new(text).size(12.0).color(color)
        };
        ui.add(egui::Label::new(rich).truncate());
    });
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
