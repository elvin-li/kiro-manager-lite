// API 反代模态框：添加/编辑供应商、模型列表管理与 models.dev 元数据自动补全
use crate::events::{emit, repaint, toast, AppEvent};
use crate::i18n::{t, t_fmt, tr};
use crate::relay::{
    ensure_relay_server, fetch_relay_model_meta, fetch_relay_models, format_effort_levels,
    format_token_count, list_relay_state, normalize_base_url, relay_display_name, relay_endpoints,
    relay_server_status, test_relay_latency, upsert_relay_provider,
};
use crate::runtime::spawn;
use crate::types::{
    RelayFetchedModel, RelayLatencyResult, RelayModel, RelayModelFetchResult, RelayModelMetaResult,
    RelayProvider, RelayProviderInput, RELAY_EFFORT_LEVELS, RELAY_PROTOCOLS,
};
use crate::ui::icons::Icon;
use crate::ui::theme::ThemePalette;
use crate::ui::views::context::{RelayModalRequest, UiShared};
use crate::ui::widgets::{
    ant_checkbox, ant_button, ant_tag, modal_window, strong, BtnKind, BtnSize, TagColor,
};
use egui::{Align, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Vec2};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

fn protocol_label(proto: &str) -> &'static str {
    match proto {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI Chat",
        "responses" => "OpenAI Responses",
        _ => "Unknown",
    }
}

#[derive(Default)]
struct RelayModalsInbox {
    latency_done: Option<RelayLatencyResult>,
    fetch_models_done: Option<Result<RelayModelFetchResult, String>>,
    fetch_meta_done: Option<RelayModelMetaResult>,
    server_ensured: Option<Result<(), String>>,
}

#[derive(Clone)]
struct EditableModelRow {
    id: String,
    name: String,
    context_buf: String,
    max_output_buf: String,
    images: Option<bool>,
    efforts: Vec<String>,
    efforts_open: bool,
}

impl EditableModelRow {
    fn from_model(m: &RelayModel) -> Self {
        Self {
            id: m.id.clone(),
            name: m.name.clone().unwrap_or_default(),
            context_buf: m.context_window.map(|v| v.to_string()).unwrap_or_default(),
            max_output_buf: m.max_output_tokens.map(|v| v.to_string()).unwrap_or_default(),
            images: m.images,
            efforts: m.efforts.clone().unwrap_or_default(),
            efforts_open: false,
        }
    }

    fn to_model(&self) -> RelayModel {
        let id = self.id.trim().to_string();
        let name = {
            let n = self.name.trim();
            if n.is_empty() {
                None
            } else {
                Some(n.to_string())
            }
        };
        let context_window = self.context_buf.trim().parse::<u64>().ok().filter(|&v| v > 0);
        let max_output_tokens = self
            .max_output_buf
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0);
        let efforts = if self.efforts.is_empty() {
            None
        } else {
            Some(self.efforts.clone())
        };
        RelayModel {
            id,
            name,
            context_window,
            max_output_tokens,
            images: self.images,
            efforts,
        }
    }
}

pub struct RelayModalsState {
    // Add/Edit Provider Modal
    provider_open: bool,
    editing_id: Option<String>,
    name_buf: String,
    note_buf: String,
    website_buf: String,
    base_url_buf: String,
    api_key_buf: String,
    key_revealed: bool,
    protocols: Vec<String>,
    default_model_buf: String,
    preserved_models: Vec<RelayModel>,

    latency_busy: bool,
    latency_result: Option<RelayLatencyResult>,

    // Model Management Modal
    models_open: bool,
    models_provider: Option<RelayProvider>,
    model_rows: Vec<EditableModelRow>,
    models_default_id: String,
    new_model_id: String,

    // Shared async fetch/meta state
    fetch_busy: bool,
    meta_busy: bool,
    picker_open: bool,
    fetched_models: Vec<RelayFetchedModel>,
    picker_selected: HashSet<String>,
    picker_search: String,
    picker_only_selected: bool,

    inbox: Arc<Mutex<RelayModalsInbox>>,
}

impl Default for RelayModalsState {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayModalsState {
    pub fn new() -> Self {
        Self {
            provider_open: false,
            editing_id: None,
            name_buf: String::new(),
            note_buf: String::new(),
            website_buf: String::new(),
            base_url_buf: String::new(),
            api_key_buf: String::new(),
            key_revealed: false,
            protocols: vec![
                "anthropic".to_string(),
                "openai".to_string(),
                "responses".to_string(),
            ],
            default_model_buf: String::new(),
            preserved_models: Vec::new(),
            latency_busy: false,
            latency_result: None,
            models_open: false,
            models_provider: None,
            model_rows: Vec::new(),
            models_default_id: String::new(),
            new_model_id: String::new(),
            fetch_busy: false,
            meta_busy: false,
            picker_open: false,
            fetched_models: Vec::new(),
            picker_selected: HashSet::new(),
            picker_search: String::new(),
            picker_only_selected: false,
            inbox: Arc::new(Mutex::new(RelayModalsInbox::default())),
        }
    }

    pub fn open(&mut self, req: RelayModalRequest) {
        match req {
            RelayModalRequest::AddProvider => {
                self.provider_open = true;
                self.editing_id = None;
                self.name_buf.clear();
                self.note_buf.clear();
                self.website_buf.clear();
                self.base_url_buf.clear();
                self.api_key_buf.clear();
                self.key_revealed = false;
                self.protocols = vec![
                    "anthropic".to_string(),
                    "openai".to_string(),
                    "responses".to_string(),
                ];
                self.default_model_buf.clear();
                self.preserved_models.clear();
                self.latency_result = None;
                self.latency_busy = false;
                self.fetch_busy = false;
                self.meta_busy = false;
                self.picker_open = false;
            }
            RelayModalRequest::EditProvider(id) => {
                let state = list_relay_state();
                let Some(p) = state.providers.into_iter().find(|p| p.id == id) else {
                    toast("error", t("relay.providerNotFound"));
                    return;
                };
                self.provider_open = true;
                self.editing_id = Some(p.id);
                self.name_buf = p.name;
                self.note_buf = p.note.unwrap_or_default();
                self.website_buf = p.website_url.unwrap_or_default();
                self.base_url_buf = p.base_url;
                self.api_key_buf = p.api_key;
                self.key_revealed = false;
                self.protocols = p.protocols;
                self.default_model_buf = p.default_model.unwrap_or_default();
                self.preserved_models = p.models;
                self.latency_result = None;
                self.latency_busy = false;
                self.fetch_busy = false;
                self.meta_busy = false;
                self.picker_open = false;
            }
            RelayModalRequest::EditModels(id) => {
                let state = list_relay_state();
                let Some(p) = state.providers.into_iter().find(|p| p.id == id) else {
                    toast("error", t("relay.providerNotFound"));
                    return;
                };
                self.models_open = true;
                self.model_rows = p.models.iter().map(EditableModelRow::from_model).collect();
                self.models_default_id = p.default_model.clone().unwrap_or_default();
                self.new_model_id.clear();
                self.models_provider = Some(p);
                self.fetch_busy = false;
                self.meta_busy = false;
                self.picker_open = false;
                self.fetched_models.clear();
                self.picker_selected.clear();
                self.picker_search.clear();
                self.picker_only_selected = false;
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        self.drain_inbox();
        let palette = shared.palette;

        if self.provider_open {
            self.render_provider_modal(ctx, palette);
        }
        if self.models_open {
            self.render_models_modal(ctx, palette);
        }
    }

    fn drain_inbox(&mut self) {
        let (latency_done, fetch_models_done, fetch_meta_done, server_ensured) = {
            let mut g = self.inbox.lock().unwrap();
            (
                g.latency_done.take(),
                g.fetch_models_done.take(),
                g.fetch_meta_done.take(),
                g.server_ensured.take(),
            )
        };

        if let Some(res) = latency_done {
            self.latency_busy = false;
            self.latency_result = Some(res);
        }

        if let Some(res) = fetch_models_done {
            self.fetch_busy = false;
            match res {
                Ok(data) => {
                    let count = data.models.len();
                    if count == 0 {
                        toast("warn", t("relay.fetchModelsEmpty"));
                        return;
                    }
                    self.fetched_models = data.models;
                    self.picker_selected = if self.models_open {
                        self.model_rows
                            .iter()
                            .map(|r| r.id.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    } else {
                        self.preserved_models.iter().map(|m| m.id.clone()).collect()
                    };
                    self.picker_open = true;
                    let cnt_s = count.to_string();
                    toast("success", t_fmt("relay.fetchModelsResult", &[("count", &cnt_s)]));
                }
                Err(e) => {
                    toast("error", t_fmt("relay.fetchModelsError", &[("error", &e)]));
                }
            }
        }

        if let Some(meta_res) = fetch_meta_done {
            self.meta_busy = false;
            if let Some(err) = meta_res.models_dev_error {
                toast("warn", format!("models.dev: {err}"));
            }
            let mut filled = 0usize;
            if self.models_open {
                for row in &mut self.model_rows {
                    let id = row.id.trim();
                    if let Some(meta) = meta_res.metadata.get(id) {
                        let mut changed = false;
                        if row.context_buf.trim().is_empty() {
                            if let Some(cw) = meta.context_window {
                                row.context_buf = cw.to_string();
                                changed = true;
                            }
                        }
                        if row.max_output_buf.trim().is_empty() {
                            if let Some(mo) = meta.max_output_tokens {
                                row.max_output_buf = mo.to_string();
                                changed = true;
                            }
                        }
                        if row.images.is_none() {
                            if let Some(img) = meta.images {
                                row.images = Some(img);
                                changed = true;
                            }
                        }
                        if row.efforts.is_empty() {
                            if let Some(ref eff) = meta.efforts {
                                if !eff.is_empty() {
                                    row.efforts = eff.clone();
                                    changed = true;
                                }
                            }
                        }
                        if changed {
                            filled += 1;
                        }
                    }
                }
            } else {
                for m in &mut self.preserved_models {
                    if let Some(meta) = meta_res.metadata.get(&m.id) {
                        let mut changed = false;
                        if m.context_window.is_none() {
                            if let Some(cw) = meta.context_window {
                                m.context_window = Some(cw);
                                changed = true;
                            }
                        }
                        if m.max_output_tokens.is_none() {
                            if let Some(mo) = meta.max_output_tokens {
                                m.max_output_tokens = Some(mo);
                                changed = true;
                            }
                        }
                        if m.images.is_none() {
                            if let Some(img) = meta.images {
                                m.images = Some(img);
                                changed = true;
                            }
                        }
                        if m.efforts.as_ref().map_or(true, |e| e.is_empty()) {
                            if let Some(ref eff) = meta.efforts {
                                if !eff.is_empty() {
                                    m.efforts = Some(eff.clone());
                                    changed = true;
                                }
                            }
                        }
                        if changed {
                            filled += 1;
                        }
                    }
                }
            }
            toast(
                "success",
                format!("{} ({filled})", tr("relay.metaFilled", "已补全元数据")),
            );
        }

        if let Some(Err(e)) = server_ensured {
            toast("warn", format!("{}: {e}", t("relay.serverStartFailed")));
        }
    }

    fn trigger_latency_test(&mut self) {
        if self.latency_busy {
            return;
        }
        let base_url = self.base_url_buf.clone();
        let api_key = self.api_key_buf.clone();
        self.latency_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = test_relay_latency(&base_url, &api_key).await;
            inbox.lock().unwrap().latency_done = Some(res);
            repaint();
        });
    }

    fn trigger_fetch_models(&mut self, base_url: String, api_key: String, protocols: Vec<String>) {
        if self.fetch_busy {
            return;
        }
        self.fetch_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = fetch_relay_models(&base_url, &api_key, &protocols).await;
            inbox.lock().unwrap().fetch_models_done = Some(res);
            repaint();
        });
    }

    fn trigger_fetch_meta(&mut self, base_url: String, ids: Vec<String>) {
        if self.meta_busy || ids.is_empty() {
            return;
        }
        self.meta_busy = true;
        let inbox = self.inbox.clone();
        spawn(async move {
            let res = fetch_relay_model_meta(&base_url, &ids).await;
            inbox.lock().unwrap().fetch_meta_done = Some(res);
            repaint();
        });
    }

    fn save_provider(&mut self) {
        let name = self.name_buf.trim().to_string();
        if name.is_empty() {
            toast("error", t("relay.nameRequired"));
            return;
        }
        let base_url = self.base_url_buf.trim().to_string();
        if base_url.is_empty() {
            toast("error", t("relay.baseUrlRequired"));
            return;
        }
        let api_key = self.api_key_buf.trim().to_string();
        if api_key.is_empty() {
            toast("error", t("relay.apiKeyRequired"));
            return;
        }
        if self.protocols.is_empty() {
            toast("error", t("relay.protocolsRequired"));
            return;
        }

        let input = RelayProviderInput {
            id: self.editing_id.clone(),
            name: name.clone(),
            note: Some(self.note_buf.trim().to_string()).filter(|s| !s.is_empty()),
            website_url: Some(self.website_buf.trim().to_string()).filter(|s| !s.is_empty()),
            api_key,
            base_url,
            protocols: self.protocols.clone(),
            models: self.preserved_models.clone(),
            default_model: Some(self.default_model_buf.trim().to_string())
                .filter(|s| !s.is_empty()),
        };

        let is_edit = self.editing_id.is_some();
        match upsert_relay_provider(input) {
            Ok(_) => {
                toast(
                    "success",
                    t_fmt(
                        if is_edit {
                            "relay.providerSaved"
                        } else {
                            "relay.providerAdded"
                        },
                        &[("name", &name)],
                    ),
                );
                self.provider_open = false;
                let inbox = self.inbox.clone();
                spawn(async move {
                    let res = ensure_relay_server().await.map(|_| ());
                    emit(AppEvent::RelayStatusChanged(relay_server_status()));
                    inbox.lock().unwrap().server_ensured = Some(res);
                    repaint();
                });
            }
            Err(e) => toast("error", format!("{}: {e}", t("relay.saveFailed"))),
        }
    }

    fn save_models(&mut self) {
        let Some(prov) = self.models_provider.clone() else {
            return;
        };
        let models: Vec<RelayModel> = self
            .model_rows
            .iter()
            .filter(|r| !r.id.trim().is_empty())
            .map(EditableModelRow::to_model)
            .collect();

        let default_model = if !self.models_default_id.trim().is_empty()
            && models.iter().any(|m| m.id == self.models_default_id.trim())
        {
            Some(self.models_default_id.trim().to_string())
        } else {
            models.first().map(|m| m.id.clone())
        };

        let input = RelayProviderInput {
            id: Some(prov.id.clone()),
            name: prov.name.clone(),
            note: prov.note.clone(),
            website_url: prov.website_url.clone(),
            api_key: prov.api_key.clone(),
            base_url: prov.base_url.clone(),
            protocols: prov.protocols.clone(),
            models,
            default_model,
        };

        match upsert_relay_provider(input) {
            Ok(_) => {
                toast("success", t_fmt("relay.providerSaved", &[("name", &prov.name)]));
                self.models_open = false;
                emit(AppEvent::RelayStatusChanged(relay_server_status()));
            }
            Err(e) => toast("error", format!("{}: {e}", t("relay.saveFailed"))),
        }
    }

    fn apply_picker_selection(&mut self) {
        if self.models_open {
            let mut next: Vec<EditableModelRow> = self
                .model_rows
                .iter()
                .filter(|r| self.picker_selected.contains(r.id.trim()))
                .cloned()
                .collect();
            for fm in &self.fetched_models {
                if self.picker_selected.contains(&fm.id)
                    && !next.iter().any(|r| r.id.trim() == fm.id)
                {
                    next.push(EditableModelRow {
                        id: fm.id.clone(),
                        name: fm.name.clone().unwrap_or_default(),
                        context_buf: String::new(),
                        max_output_buf: String::new(),
                        images: None,
                        efforts: Vec::new(),
                        efforts_open: false,
                    });
                }
            }
            self.model_rows = next;
        } else {
            let mut next: Vec<RelayModel> = self
                .preserved_models
                .iter()
                .filter(|m| self.picker_selected.contains(&m.id))
                .cloned()
                .collect();
            for fm in &self.fetched_models {
                if self.picker_selected.contains(&fm.id) && !next.iter().any(|m| m.id == fm.id) {
                    next.push(RelayModel {
                        id: fm.id.clone(),
                        name: fm.name.clone(),
                        ..Default::default()
                    });
                }
            }
            self.preserved_models = next;
        }
        self.picker_open = false;
    }

    // ============ 1. 添加 / 编辑供应商弹窗 ============

    fn render_provider_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let mut open = self.provider_open;
        let title = if self.editing_id.is_some() {
            t_fmt("relay.editProviderTitle", &[("name", self.name_buf.trim())])
        } else {
            t("relay.addProviderTitle")
        };

        let mut want_save = false;
        let mut want_latency = false;
        let mut want_fetch = false;
        let mut want_meta = false;

        modal_window(ctx, "relay_provider_modal", &title, 640.0, &mut open, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("relay_provider_modal_scroll")
                .max_height(560.0)
                .show(ui, |ui| {
                    // Name
                    form_row(ui, palette, &t("relay.fieldName"), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.name_buf)
                                .desired_width(f32::INFINITY)
                                .hint_text(t("relay.namePlaceholder")),
                        );
                    });
                    ui.add_space(10.0);

                    // Base URL + normalized endpoint preview
                    form_row(ui, palette, "Base URL", |ui| {
                        ui.vertical(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.base_url_buf)
                                    .desired_width(f32::INFINITY)
                                    .font(egui::TextStyle::Monospace)
                                    .hint_text("https://api.example.com"),
                            );
                            if !self.base_url_buf.trim().is_empty() {
                                if let Ok(norm) = normalize_base_url(&self.base_url_buf) {
                                    let (anth_ep, oai_ep) = relay_endpoints(&norm);
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(format!("Anthropic: {anth_ep}  ·  OpenAI: {oai_ep}"))
                                            .monospace()
                                            .size(11.0)
                                            .color(palette.text_muted),
                                    );
                                }
                            }
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(t("relay.baseUrlHint"))
                                    .size(11.0)
                                    .color(palette.text_muted),
                            );
                        });
                    });
                    ui.add_space(10.0);

                    // API Key (masked + reveal)
                    form_row(ui, palette, "API Key", |ui| {
                        ui.horizontal(|ui| {
                            let w = (ui.available_width() - 68.0).max(160.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.api_key_buf)
                                    .password(!self.key_revealed)
                                    .desired_width(w)
                                    .font(egui::TextStyle::Monospace)
                                    .hint_text(t("relay.apiKeyPlaceholder")),
                            );
                            let icon = if self.key_revealed {
                                Icon::EyeOff
                            } else {
                                Icon::Eye
                            };
                            if ant_button(
                                ui,
                                palette,
                                "",
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(icon),
                            )
                            .clicked()
                            {
                                self.key_revealed = !self.key_revealed;
                            }
                        });
                    });
                    ui.add_space(10.0);

                    // Note & Website (optional)
                    form_row(ui, palette, &tr("common.note", "备注"), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.note_buf)
                                .desired_width(f32::INFINITY)
                                .hint_text(t("relay.notePlaceholder")),
                        );
                    });
                    ui.add_space(10.0);
                    form_row(ui, palette, &tr("relay.websiteLabel", "官网"), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.website_buf)
                                .desired_width(f32::INFINITY)
                                .hint_text(t("relay.websitePlaceholder")),
                        );
                    });
                    ui.add_space(12.0);

                    // Protocol checkboxes
                    form_row(ui, palette, &t("relay.fieldProtocols"), |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 14.0;
                                for &proto in RELAY_PROTOCOLS {
                                    let mut checked =
                                        self.protocols.iter().any(|p| p == proto);
                                    if ant_checkbox(ui, palette, &mut checked, protocol_label(proto))
                                        .changed()
                                    {
                                        if checked {
                                            if !self.protocols.iter().any(|p| p == proto) {
                                                self.protocols.push(proto.to_string());
                                            }
                                        } else {
                                            self.protocols.retain(|p| p != proto);
                                        }
                                    }
                                }
                            });
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new(t("relay.protocolsHint"))
                                    .size(11.0)
                                    .color(palette.text_muted),
                            );
                        });
                    });
                    ui.add_space(12.0);

                    // Async tools row: latency test, fetch models, fetch models.dev metadata
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let lat_lbl = if self.latency_busy {
                            "…".to_string()
                        } else {
                            t("relay.testLatency")
                        };
                        ui.add_enabled_ui(!self.latency_busy, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                &lat_lbl,
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(Icon::Activity),
                            )
                            .clicked()
                            {
                                want_latency = true;
                            }
                        });
                        let fetch_lbl = if self.fetch_busy {
                            t("relay.pickerFetching")
                        } else {
                            t("relay.fetchModels")
                        };
                        ui.add_enabled_ui(!self.fetch_busy, |ui| {
                            if ant_button(
                                ui,
                                palette,
                                &fetch_lbl,
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(Icon::Download),
                            )
                            .clicked()
                            {
                                want_fetch = true;
                            }
                        });
                        let meta_lbl = if self.meta_busy {
                            t("relay.pickerMetaLoading")
                        } else {
                            tr("relay.fetchMeta", "补全 models.dev 元数据")
                        };
                        ui.add_enabled_ui(
                            !self.meta_busy && !self.preserved_models.is_empty(),
                            |ui| {
                                if ant_button(
                                    ui,
                                    palette,
                                    &meta_lbl,
                                    BtnKind::Default,
                                    BtnSize::Small,
                                    Some(Icon::Sparkles),
                                )
                                .clicked()
                                {
                                    want_meta = true;
                                }
                            },
                        );

                        let cnt = self.preserved_models.len().to_string();
                        ant_tag(
                            ui,
                            palette,
                            &t_fmt("relay.modelCount", &[("count", &cnt)]),
                            if self.preserved_models.is_empty() {
                                TagColor::Warning
                            } else {
                                TagColor::Success
                            },
                        );
                    });

                    if let Some(ref res) = self.latency_result {
                        ui.add_space(8.0);
                        let (lbl, col) = if res.ok {
                            let status = res.status.unwrap_or(0).to_string();
                            let ms = res.latency_ms.unwrap_or(0).to_string();
                            (
                                format!(
                                    "{} · {}",
                                    t_fmt("relay.latencyMs", &[("ms", &ms)]),
                                    t_fmt(
                                        "relay.latencyDetailOk",
                                        &[("url", &res.url), ("status", &status)],
                                    )
                                ),
                                TagColor::Success,
                            )
                        } else {
                            let err = res.error.as_deref().unwrap_or("error");
                            (
                                format!(
                                    "{} · {}",
                                    t("relay.latencyFailed"),
                                    t_fmt(
                                        "relay.latencyDetailFailed",
                                        &[("url", &res.url), ("error", err)],
                                    )
                                ),
                                TagColor::Error,
                            )
                        };
                        ant_tag(ui, palette, &lbl, col);
                    }

                    if self.picker_open {
                        ui.add_space(12.0);
                        self.render_picker_panel(ui, palette);
                    }
                });

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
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
                        self.provider_open = false;
                    }
                });
            });
        });

        if want_latency {
            self.trigger_latency_test();
        }
        if want_fetch {
            self.trigger_fetch_models(
                self.base_url_buf.clone(),
                self.api_key_buf.clone(),
                self.protocols.clone(),
            );
        }
        if want_meta {
            let ids: Vec<String> = self.preserved_models.iter().map(|m| m.id.clone()).collect();
            self.trigger_fetch_meta(self.base_url_buf.clone(), ids);
        }
        if want_save {
            self.save_provider();
        }
        if !open {
            self.provider_open = false;
        }
    }

    // ============ 2. 模型管理弹窗 ============

    fn render_models_modal(&mut self, ctx: &egui::Context, palette: &ThemePalette) {
        let Some(prov) = self.models_provider.clone() else {
            self.models_open = false;
            return;
        };
        let mut open = self.models_open;
        let title = format!("{} · {}", prov.name, t("relay.fieldModels"));

        let mut want_save = false;
        let mut want_fetch = false;
        let mut want_meta = false;

        modal_window(ctx, "relay_models_modal", &title, 860.0, &mut open, |ui| {
            ui.label(
                RichText::new(t("relay.modelsHint"))
                    .size(11.5)
                    .color(palette.text_muted),
            );
            ui.add_space(10.0);

            // Top action toolbar
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let fetch_lbl = if self.fetch_busy {
                    t("relay.pickerFetching")
                } else {
                    t("relay.fetchModels")
                };
                ui.add_enabled_ui(!self.fetch_busy, |ui| {
                    if ant_button(
                        ui,
                        palette,
                        &fetch_lbl,
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Download),
                    )
                    .clicked()
                    {
                        want_fetch = true;
                    }
                });
                let meta_lbl = if self.meta_busy {
                    t("relay.pickerMetaLoading")
                } else {
                    tr("relay.fetchMeta", "补全 models.dev 元数据")
                };
                ui.add_enabled_ui(!self.meta_busy && !self.model_rows.is_empty(), |ui| {
                    if ant_button(
                        ui,
                        palette,
                        &meta_lbl,
                        BtnKind::Default,
                        BtnSize::Small,
                        Some(Icon::Sparkles),
                    )
                    .clicked()
                    {
                        want_meta = true;
                    }
                });

                ui.add_space(12.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_model_id)
                        .desired_width(210.0)
                        .font(egui::TextStyle::Monospace)
                        .hint_text(t("relay.modelIdPlaceholder")),
                );
                if ant_button(
                    ui,
                    palette,
                    &t("relay.addModel"),
                    BtnKind::Default,
                    BtnSize::Small,
                    Some(Icon::Plus),
                )
                .clicked()
                {
                    let id = self.new_model_id.trim().to_string();
                    if !id.is_empty() && !self.model_rows.iter().any(|r| r.id.trim() == id) {
                        self.model_rows.push(EditableModelRow {
                            id,
                            name: String::new(),
                            context_buf: String::new(),
                            max_output_buf: String::new(),
                            images: None,
                            efforts: Vec::new(),
                            efforts_open: false,
                        });
                        self.new_model_id.clear();
                    }
                }
            });

            if self.picker_open {
                ui.add_space(10.0);
                self.render_picker_panel(ui, palette);
            }

            ui.add_space(12.0);

            // Configured models list
            if self.model_rows.is_empty() {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(t("relay.modelsEmpty"))
                            .size(13.0)
                            .color(palette.text_muted),
                    );
                });
                ui.add_space(20.0);
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("relay_models_rows_scroll")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        let mut remove_idx: Option<usize> = None;
                        let mut set_default_id: Option<String> = None;

                        for (idx, row) in self.model_rows.iter_mut().enumerate() {
                            if idx > 0 {
                                ui.add_space(8.0);
                            }
                            let is_default = self.models_default_id == row.id.trim()
                                || (self.models_default_id.is_empty() && idx == 0);
                            Frame::new()
                                .fill(palette.bg_block)
                                .stroke(Stroke::new(
                                    1.0,
                                    if is_default {
                                        palette.primary
                                    } else {
                                        palette.border
                                    },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.add(
                                            egui::TextEdit::singleline(&mut row.id)
                                                .desired_width(185.0)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text(t("relay.colModelId")),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut row.name)
                                                .desired_width(150.0)
                                                .hint_text(t("relay.colDisplayName")),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut row.context_buf)
                                                .desired_width(82.0)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text("200000"),
                                        );
                                        if let Ok(cw) = row.context_buf.trim().parse::<u64>() {
                                            if cw > 0 {
                                                ui.label(
                                                    RichText::new(format_token_count(cw))
                                                        .size(11.0)
                                                        .color(palette.text_muted),
                                                );
                                            }
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(&mut row.max_output_buf)
                                                .desired_width(74.0)
                                                .font(egui::TextStyle::Monospace)
                                                .hint_text("64000"),
                                        );
                                        let mut img_on = row.images.unwrap_or(false);
                                        if ant_checkbox(
                                            ui,
                                            palette,
                                            &mut img_on,
                                            &t("relay.colImages"),
                                        )
                                        .changed()
                                        {
                                            row.images = Some(img_on);
                                        }
                                        let eff_lbl = if row.efforts.is_empty() {
                                            t("relay.effortsNotSet")
                                        } else {
                                            format_effort_levels(&row.efforts)
                                        };
                                        if ant_button(
                                            ui,
                                            palette,
                                            &eff_lbl,
                                            BtnKind::Default,
                                            BtnSize::Small,
                                            None,
                                        )
                                        .clicked()
                                        {
                                            row.efforts_open = !row.efforts_open;
                                        }
                                        if is_default {
                                            ant_tag(
                                                ui,
                                                palette,
                                                &t("relay.fieldDefaultModel"),
                                                TagColor::Processing,
                                            );
                                        } else if ant_button(
                                            ui,
                                            palette,
                                            &tr("common.default", "默认"),
                                            BtnKind::Text,
                                            BtnSize::Small,
                                            None,
                                        )
                                        .clicked()
                                        {
                                            set_default_id = Some(row.id.trim().to_string());
                                        }
                                        if ant_button(
                                            ui,
                                            palette,
                                            "",
                                            BtnKind::Danger,
                                            BtnSize::Small,
                                            Some(Icon::Trash),
                                        )
                                        .clicked()
                                        {
                                            remove_idx = Some(idx);
                                        }
                                    });

                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "→ {}",
                                            relay_display_name(
                                                row.id.trim(),
                                                Some(row.name.trim()).filter(|s| !s.is_empty()),
                                            )
                                        ))
                                        .monospace()
                                        .size(11.0)
                                        .color(palette.text_muted),
                                    );

                                    if row.efforts_open {
                                        ui.add_space(6.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            for &lvl in RELAY_EFFORT_LEVELS {
                                                let mut on = row.efforts.iter().any(|e| e == lvl);
                                                if ant_checkbox(ui, palette, &mut on, lvl).changed()
                                                {
                                                    if on {
                                                        if !row.efforts.iter().any(|e| e == lvl) {
                                                            row.efforts.push(lvl.to_string());
                                                        }
                                                    } else {
                                                        row.efforts.retain(|e| e != lvl);
                                                    }
                                                }
                                            }
                                        });
                                    }
                                });
                        }

                        if let Some(def) = set_default_id {
                            self.models_default_id = def;
                        }
                        if let Some(i) = remove_idx {
                            let removed = self.model_rows.remove(i);
                            if self.models_default_id == removed.id.trim() {
                                self.models_default_id.clear();
                            }
                        }
                    });
            }

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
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
                        self.models_open = false;
                    }
                });
            });
        });

        if want_fetch {
            self.trigger_fetch_models(
                prov.base_url.clone(),
                prov.api_key.clone(),
                prov.protocols.clone(),
            );
        }
        if want_meta {
            let ids: Vec<String> = self
                .model_rows
                .iter()
                .map(|r| r.id.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            self.trigger_fetch_meta(prov.base_url.clone(), ids);
        }
        if want_save {
            self.save_models();
        }
        if !open {
            self.models_open = false;
        }
    }

    fn render_picker_panel(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let mut want_apply = false;
        let mut want_close = false;

        Frame::new()
            .fill(palette.bg_card)
            .stroke(Stroke::new(1.0, palette.primary))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(strong(t("relay.pickerTitle"), 13.0).color(palette.text_primary));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.picker_search)
                            .desired_width(180.0)
                            .hint_text(t("relay.pickerSearch")),
                    );
                    ant_checkbox(
                        ui,
                        palette,
                        &mut self.picker_only_selected,
                        &t("relay.pickerOnlySelected"),
                    );
                    if ant_button(
                        ui,
                        palette,
                        &t("relay.pickerSelectAll"),
                        BtnKind::Text,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        for fm in &self.fetched_models {
                            self.picker_selected.insert(fm.id.clone());
                        }
                    }
                    if ant_button(
                        ui,
                        palette,
                        &t("relay.pickerSelectNone"),
                        BtnKind::Text,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        self.picker_selected.clear();
                    }
                });

                ui.add_space(6.0);
                let needle = self.picker_search.trim().to_lowercase();
                egui::ScrollArea::vertical()
                    .id_salt("relay_picker_scroll")
                    .max_height(180.0)
                    .show(ui, |ui| {
                        let mut any = false;
                        for fm in &self.fetched_models {
                            let is_sel = self.picker_selected.contains(&fm.id);
                            if self.picker_only_selected && !is_sel {
                                continue;
                            }
                            if !needle.is_empty()
                                && !fm.id.to_lowercase().contains(&needle)
                                && !fm
                                    .name
                                    .as_deref()
                                    .unwrap_or("")
                                    .to_lowercase()
                                    .contains(&needle)
                            {
                                continue;
                            }
                            any = true;
                            let mut checked = is_sel;
                            let lbl = match fm.name.as_deref().filter(|s| !s.is_empty() && *s != fm.id)
                            {
                                Some(n) => format!("{} ({n})", fm.id),
                                None => fm.id.clone(),
                            };
                            if ant_checkbox(ui, palette, &mut checked, &lbl).changed() {
                                if checked {
                                    self.picker_selected.insert(fm.id.clone());
                                } else {
                                    self.picker_selected.remove(&fm.id);
                                }
                            }
                        }
                        if !any {
                            ui.label(
                                RichText::new(t("relay.pickerNoMatch"))
                                    .size(12.0)
                                    .color(palette.text_muted),
                            );
                        }
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.apply", "应用所选"),
                            BtnKind::Primary,
                            BtnSize::Small,
                            None,
                        )
                        .clicked()
                        {
                            want_apply = true;
                        }
                        if ant_button(
                            ui,
                            palette,
                            &tr("common.cancel", "取消"),
                            BtnKind::Default,
                            BtnSize::Small,
                            None,
                        )
                        .clicked()
                        {
                            want_close = true;
                        }
                    });
                });
            });

        if want_apply {
            self.apply_picker_selection();
        } else if want_close {
            self.picker_open = false;
        }
    }
}

fn form_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    content: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_top(|ui| {
        ui.allocate_ui(Vec2::new(88.0, 26.0), |ui| {
            ui.label(strong(label, 12.5).color(palette.text_primary));
        });
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width().max(160.0), 0.0),
            Layout::top_down(Align::Min),
            content,
        );
    });
}
