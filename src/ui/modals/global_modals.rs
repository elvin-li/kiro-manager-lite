use crate::accounts::refresh_log::{clear_refresh_task_logs, get_refresh_task_logs};
use crate::accounts::scheduler::{
    cancel_task, scheduler_snapshot as account_scheduler_snapshot, AccountLane,
};
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_xlsx;
use crate::gateway::scheduler::{cancel_sync, scheduler_snapshot as key_scheduler_snapshot};
use crate::i18n::{t, t_fmt, tr};
use crate::runtime::spawn;
use crate::store::{get_settings, set_settings};
use crate::types::{
    RefreshStepResult, RefreshTaskItem, RefreshTaskLog, UpdateCheckResult, UpdateProgress,
    XlsxColumn, XlsxSheet,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, format_bytes, format_full_datetime,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::views::tools::solid_danger_button;
use crate::ui::widgets::{
    ant_button, ant_tag, chip_toggle, modal_window, strong, BtnKind, BtnSize,
};
use crate::updater::check_for_update;
use crate::updater::installer::{
    cancel_update, download_update, get_update_progress, install_update,
};
use crate::utils::now_ms;
use egui::{
    pos2, Color32, CornerRadius, FontId, Frame, Margin, Rect, RichText, Sense, Stroke, Vec2,
};
use serde_json::{json, Value};
use std::sync::mpsc::{self, Receiver, Sender};

enum GlobalMsg {
    StartupCheck(Result<UpdateCheckResult, String>),
    ManualCheck(Result<UpdateCheckResult, String>),
    DownloadResult(Result<UpdateProgress, String>),
    CancelResult(Result<UpdateProgress, String>),
    InstallError(String),
    ExportDone(Result<bool, String>),
}

pub struct GlobalModalsState {
    pub close_confirm_open: bool,
    pub quit_confirm_open: bool,
    pub has_update: bool,

    close_remember: bool,

    // Update modals
    update_modal_open: bool,
    update_overlay_open: bool,
    update_checking: bool,
    update_check_error: Option<String>,
    update_info: Option<UpdateCheckResult>,
    update_progress: UpdateProgress,

    // Refresh task logs & detail modals
    refresh_logs_open: bool,
    refresh_logs_scope: String,
    refresh_logs_cache: Vec<RefreshTaskLog>,
    refresh_logs_clear_confirm: bool,
    refresh_logs_abort_confirm_id: Option<String>,

    refresh_detail_id: Option<String>,
    refresh_detail_search: String,
    refresh_detail_filter: &'static str,
    refresh_detail_exporting: bool,
    refresh_detail_error_view: Option<(String, String)>,

    tx: Sender<GlobalMsg>,
    rx: Receiver<GlobalMsg>,
}

impl Default for GlobalModalsState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            close_confirm_open: false,
            quit_confirm_open: false,
            has_update: false,
            close_remember: false,
            update_modal_open: false,
            update_overlay_open: false,
            update_checking: false,
            update_check_error: None,
            update_info: None,
            update_progress: get_update_progress(),
            refresh_logs_open: false,
            refresh_logs_scope: "account".to_string(),
            refresh_logs_cache: Vec::new(),
            refresh_logs_clear_confirm: false,
            refresh_logs_abort_confirm_id: None,
            refresh_detail_id: None,
            refresh_detail_search: String::new(),
            refresh_detail_filter: "all",
            refresh_detail_exporting: false,
            refresh_detail_error_view: None,
            tx,
            rx,
        }
    }
}

impl GlobalModalsState {
    pub fn open_update(&mut self) {
        let phase = self.update_progress.phase.as_str();
        if matches!(phase, "downloading" | "verifying" | "ready" | "installing") {
            self.update_overlay_open = true;
            return;
        }
        self.update_modal_open = true;
        if self.update_info.is_none() && !self.update_checking {
            self.update_checking = true;
            self.update_check_error = None;
            let tx = self.tx.clone();
            spawn(async move {
                let res = check_for_update().await;
                let _ = tx.send(GlobalMsg::ManualCheck(res));
                repaint();
            });
        }
    }

    pub fn open_refresh_logs(&mut self, scope: String) {
        self.refresh_logs_scope = if scope == "apikey" {
            "apikey".to_string()
        } else {
            "account".to_string()
        };
        self.refresh_logs_cache = get_refresh_task_logs();
        self.refresh_logs_clear_confirm = false;
        self.refresh_logs_abort_confirm_id = None;
        self.refresh_logs_open = true;
    }

    pub fn open_refresh_detail(&mut self, log_id: String) {
        self.refresh_logs_cache = get_refresh_task_logs();
        self.refresh_detail_id = Some(log_id);
        self.refresh_detail_search.clear();
        self.refresh_detail_filter = "all";
        self.refresh_detail_error_view = None;
    }

    pub fn has_update(&self) -> bool {
        self.has_update
    }

    pub fn start_startup_update_check(&mut self) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        let tx = self.tx.clone();
        spawn(async move {
            let res = check_for_update().await;
            let _ = tx.send(GlobalMsg::StartupCheck(res));
            repaint();
        });
    }

    pub fn on_event(&mut self, event: &AppEvent) {
        match event {
            AppEvent::UpdateProgress(p) => {
                self.update_progress = p.clone();
            }
            AppEvent::RefreshLogUpdated(maybe_log) => {
                if let Some(entry) = maybe_log {
                    if let Some(pos) = self
                        .refresh_logs_cache
                        .iter()
                        .position(|l| l.id == entry.id)
                    {
                        self.refresh_logs_cache[pos] = entry.clone();
                    } else {
                        self.refresh_logs_cache.insert(0, entry.clone());
                    }
                } else if self.refresh_logs_open || self.refresh_detail_id.is_some() {
                    self.refresh_logs_cache = get_refresh_task_logs();
                }
            }
            _ => {}
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                GlobalMsg::StartupCheck(res) => {
                    self.update_checking = false;
                    if let Ok(info) = res {
                        self.has_update = info.has_update;
                        let show = info.has_update;
                        self.update_info = Some(info);
                        if show {
                            self.update_modal_open = true;
                        }
                    }
                }
                GlobalMsg::ManualCheck(res) => {
                    self.update_checking = false;
                    match res {
                        Ok(info) => {
                            self.has_update = info.has_update;
                            self.update_info = Some(info);
                            self.update_check_error = None;
                        }
                        Err(e) => {
                            self.update_check_error = Some(e);
                        }
                    }
                }
                GlobalMsg::DownloadResult(res) => match res {
                    Ok(p) => self.update_progress = p,
                    Err(e) => {
                        self.update_progress.phase = "error".to_string();
                        self.update_progress.error = Some(e);
                    }
                },
                GlobalMsg::CancelResult(res) => match res {
                    Ok(p) => {
                        self.update_progress = p;
                        self.update_overlay_open = false;
                    }
                    Err(e) => toast("error", e),
                },
                GlobalMsg::InstallError(e) => {
                    toast("error", format!("{}: {e}", t("components.updateInstallFailed")));
                }
                GlobalMsg::ExportDone(res) => {
                    self.refresh_detail_exporting = false;
                    match res {
                        Ok(true) => toast("success", t("common.done")),
                        Ok(false) => {}
                        Err(e) => toast("error", format!("{}: {e}", t("accountTasks.exportFailed"))),
                    }
                }
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        self.drain_messages();
        self.show_close_confirm(ctx, shared);
        self.show_quit_confirm(ctx, shared);
        self.show_update_modal(ctx, shared);
        self.show_update_overlay(ctx, shared);
        self.show_refresh_logs_modal(ctx, shared);
        self.show_refresh_detail_modal(ctx, shared);
    }

    fn show_close_confirm(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.close_confirm_open {
            return;
        }
        let pal = shared.palette;
        let mut open = self.close_confirm_open;
        let mut choice: Option<&'static str> = None;

        modal_window(
            ctx,
            "global_close_confirm",
            &t("app.closeTitle"),
            420.0,
            &mut open,
            |ui| {
                ui.label(RichText::new(t("app.closeMessage")).size(14.0));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t("app.closeDetail"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                ui.add_space(10.0);
                ui.checkbox(
                    &mut self.close_remember,
                    tr("app.closeRemember", "记住我的选择（不再询问）"),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            pal,
                            &t("app.closeMinimize"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            choice = Some("minimize");
                        }
                        if solid_danger_button(
                            ui,
                            pal,
                            &t("app.closeQuit"),
                            BtnSize::Middle,
                            None,
                            true,
                        )
                        .clicked()
                        {
                            choice = Some("quit");
                        }
                        if ant_button(
                            ui,
                            pal,
                            &t("app.closeCancel"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            choice = Some("cancel");
                        }
                    });
                });
            },
        );

        if !open {
            self.close_confirm_open = false;
            return;
        }

        if let Some(act) = choice {
            self.close_confirm_open = false;
            match act {
                "minimize" => {
                    if self.close_remember {
                        set_settings(json!({ "closeAction": "minimize" }));
                        shared.push(UiAction::ApplyThemeSettings);
                    }
                    self.close_remember = false;
                    shared.push(UiAction::HideToTray);
                }
                "quit" => {
                    if self.close_remember {
                        set_settings(json!({ "closeAction": "quit" }));
                        shared.push(UiAction::ApplyThemeSettings);
                    }
                    self.close_remember = false;
                    shared.push(UiAction::RequestQuit);
                }
                _ => {
                    self.close_remember = false;
                }
            }
        }
    }

    fn show_quit_confirm(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.quit_confirm_open {
            return;
        }
        let pal = shared.palette;
        let mut open = self.quit_confirm_open;
        let mut quit_now = false;

        modal_window(
            ctx,
            "global_quit_confirm",
            &t("app.quitTitle"),
            420.0,
            &mut open,
            |ui| {
                ui.label(t("app.quitContent"));
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if solid_danger_button(
                            ui,
                            pal,
                            &t("app.quitOk"),
                            BtnSize::Middle,
                            None,
                            true,
                        )
                        .clicked()
                        {
                            quit_now = true;
                        }
                        if ant_button(
                            ui,
                            pal,
                            &t("common.cancel"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.quit_confirm_open = false;
                        }
                    });
                });
            },
        );

        if !open {
            self.quit_confirm_open = false;
        }
        if quit_now {
            self.quit_confirm_open = false;
            shared.push(UiAction::RequestQuit);
        }
    }

    fn show_update_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.update_modal_open {
            return;
        }
        let pal = shared.palette;
        let mut open = self.update_modal_open;
        let mut start_download = false;
        let mut close_req = false;

        modal_window(
            ctx,
            "global_update_available",
            &t("components.updateTitle"),
            720.0,
            &mut open,
            |ui| {
                if self.update_checking {
                    ui.vertical_centered(|ui| {
                        ui.add_space(16.0);
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label(t("app.aboutChecking"));
                        ui.add_space(16.0);
                    });
                    return;
                }
                if let Some(ref err) = self.update_check_error {
                    ui.label(
                        RichText::new(format!("{}: {err}", t("app.aboutCheckFailed")))
                            .color(pal.danger),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            pal,
                            &t("common.retry"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            self.update_info = None;
                            self.update_check_error = None;
                            self.open_update();
                        }
                        if ant_button(
                            ui,
                            pal,
                            &t("common.close"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            close_req = true;
                        }
                    });
                    return;
                }
                let Some(ref info) = self.update_info else {
                    return;
                };

                if !info.has_update {
                    ui.vertical_centered(|ui| {
                        ui.add_space(8.0);
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Check, pal.success);
                        ui.add_space(8.0);
                        ui.label(
                            strong(t("app.updateAlreadyLatest"), 16.0).color(pal.text_primary),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t_fmt(
                                "app.aboutCurrentVersion",
                                &[("version", info.current.as_str())],
                            ))
                            .size(13.0)
                            .color(pal.text_muted),
                        );
                    });
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                &t("common.close"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                close_req = true;
                            }
                        });
                    });
                    return;
                }

                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                    paint_icon(ui.painter(), ir, Icon::Sparkles, pal.primary);
                    ui.add_space(8.0);
                    ui.label(
                        strong(t("components.updateAvailable"), 16.0).color(pal.text_primary),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let avail = ui.available_width();
                        ui.add_space(((avail - 170.0) * 0.5).max(0.0));
                        version_chip(
                            ui,
                            &format!("v{}", info.current),
                            pal.bg_block,
                            pal.text_primary,
                        );
                        ui.label(RichText::new("→").color(pal.text_muted));
                        version_chip(ui, &format!("v{}", info.latest), pal.primary, Color32::WHITE);
                    });
                    if !info.published_at.is_empty() {
                        let pub_date: String = info.published_at.chars().take(10).collect();
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t_fmt(
                                "components.updatePublishedAt",
                                &[("date", pub_date.as_str())],
                            ))
                            .size(12.0)
                            .color(pal.text_muted),
                        );
                    }
                });

                let notes = strip_download_section(&info.notes);
                if !notes.is_empty() {
                    ui.add_space(14.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(t("components.updateNotes"))
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                            ui.add_space(6.0);
                            egui::ScrollArea::vertical()
                                .id_salt("update_notes_scroll")
                                .max_height(280.0)
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(RichText::new(notes).size(13.0));
                                });
                        });
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if ant_button(
                        ui,
                        pal,
                        &t("components.updateGithubAria"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        Some(Icon::ExternalLink),
                    )
                    .clicked()
                    {
                        let _ = open::that_detached(&info.release_url);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            pal,
                            &t("components.updateStart"),
                            BtnKind::Primary,
                            BtnSize::Middle,
                            Some(Icon::Download),
                        )
                        .clicked()
                        {
                            start_download = true;
                        }
                        if ant_button(
                            ui,
                            pal,
                            &t("components.updateLater"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            close_req = true;
                        }
                    });
                });
            },
        );

        self.update_modal_open = open && !close_req;
        if start_download {
            if let Some(ver) = self.update_info.as_ref().map(|i| i.latest.clone()) {
                self.update_modal_open = false;
                self.update_overlay_open = true;
                self.start_download(ver);
            }
        }
    }

    fn start_download(&mut self, version: String) {
        self.update_progress = UpdateProgress {
            phase: "downloading".to_string(),
            version: version.clone(),
            file_name: String::new(),
            received: 0,
            total: 0,
            speed: 0.0,
            error: None,
            expected_sha256: None,
            actual_sha256: None,
        };
        let tx = self.tx.clone();
        spawn(async move {
            let res = download_update(&version).await;
            let _ = tx.send(GlobalMsg::DownloadResult(res));
            repaint();
        });
    }

    fn show_update_overlay(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.update_overlay_open {
            return;
        }
        let pal = shared.palette;
        let p = self.update_progress.clone();
        let phase = p.phase.as_str();
        let phase_title = match phase {
            "downloading" => t("components.updatePhaseDownloading"),
            "verifying" => t("components.updatePhaseVerifying"),
            "ready" => t("components.updatePhaseReady"),
            "installing" => t("components.updatePhaseInstalling"),
            "error" => t("components.updateFailed"),
            "canceled" => t("app.updateCanceled"),
            _ => t("components.updatePhasePreparing"),
        };

        let mut open = self.update_overlay_open;
        let mut cancel_req = false;
        let mut install_req = false;
        let mut retry_req = false;
        let mut close_req = false;

        modal_window(
            ctx,
            "global_update_progress",
            &phase_title,
            520.0,
            &mut open,
            |ui| {
                let sub = if p.file_name.is_empty() {
                    format!("v{}", p.version)
                } else {
                    format!("v{} · {}", p.version, p.file_name)
                };
                ui.label(RichText::new(sub).size(12.0).color(pal.text_muted));
                ui.add_space(10.0);

                let frac = if phase == "ready" || phase == "installing" {
                    1.0
                } else if p.total > 0 {
                    (p.received as f32 / p.total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let bar_col = match phase {
                    "error" => pal.danger,
                    "ready" | "installing" => pal.success,
                    _ => pal.primary,
                };
                ant_progress_bar(ui, pal, frac, bar_col);
                ui.add_space(12.0);

                let eta = if phase == "downloading" && p.speed > 0.0 && p.total > 0 {
                    let secs =
                        ((p.total.saturating_sub(p.received)) as f64 / p.speed).round() as u64;
                    if secs < 60 {
                        let s_str = secs.to_string();
                        t_fmt("components.updateEtaSeconds", &[("n", s_str.as_str())])
                    } else {
                        let m_str = ((secs + 59) / 60).to_string();
                        t_fmt("components.updateEtaMinutes", &[("n", m_str.as_str())])
                    }
                } else {
                    "-".to_string()
                };

                let total_str = if p.total > 0 {
                    format_bytes(p.total)
                } else {
                    t("components.updateSizeLoading")
                };
                let speed_str = if phase == "downloading" && p.speed > 0.0 {
                    format!("{}/s", format_bytes(p.speed as u64))
                } else {
                    "-".to_string()
                };
                let received_str = format_bytes(p.received);
                ui.columns(4, |cols| {
                    stat_cell(&mut cols[0], pal, &t("components.updateTotalSize"), &total_str);
                    stat_cell(&mut cols[1], pal, &t("components.updateReceived"), &received_str);
                    stat_cell(&mut cols[2], pal, &t("components.updateSpeed"), &speed_str);
                    stat_cell(&mut cols[3], pal, &t("components.updateRemaining"), &eta);
                });

                if let (Some(actual), Some(expected)) =
                    (p.actual_sha256.as_deref(), p.expected_sha256.as_deref())
                {
                    let matched = actual.eq_ignore_ascii_case(expected);
                    ui.add_space(12.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(strong(t("components.updateHashCheck"), 12.0));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if matched {
                                            ant_tag(
                                                ui,
                                                pal,
                                                &t("components.updateHashMatched"),
                                                TagColor::Success,
                                            );
                                        } else {
                                            ant_tag(
                                                ui,
                                                pal,
                                                &t("components.updateHashMismatch"),
                                                TagColor::Error,
                                            );
                                        }
                                    },
                                );
                            });
                            ui.add_space(6.0);
                            hash_row(
                                ui,
                                pal,
                                "GitHub",
                                expected,
                                pal.text_primary,
                                "components.updateGithubHashCopied",
                            );
                            hash_row(
                                ui,
                                pal,
                                &t("components.updateLocalFile"),
                                actual,
                                if matched { pal.text_primary } else { pal.danger },
                                "components.updateLocalHashCopied",
                            );
                        });
                }

                ui.add_space(12.0);
                match phase {
                    "error" => {
                        let fallback = t("components.updateFailed");
                        let err = p.error.as_deref().unwrap_or(fallback.as_str());
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                    }
                    "ready" => {
                        let hint = if cfg!(target_os = "macos") {
                            t("components.updateInstallHintMac")
                        } else if cfg!(target_os = "windows") {
                            t("components.updateInstallHintWindows")
                        } else {
                            t("components.updateInstallHintLinux")
                        };
                        ui.label(RichText::new(hint).size(12.5).color(pal.text_muted));
                    }
                    "installing" => {
                        ui.label(
                            RichText::new(t("components.updateQuitting"))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    "verifying" => {
                        ui.label(
                            RichText::new(t("components.updateVerifyingHint"))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    _ => {}
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if phase == "error" {
                            if ant_button(
                                ui,
                                pal,
                                &t("common.retry"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                retry_req = true;
                            }
                            if ant_button(
                                ui,
                                pal,
                                &t("common.close"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                close_req = true;
                            }
                            if let Some(ref info) = self.update_info {
                                if ant_button(
                                    ui,
                                    pal,
                                    &t("components.updateManualDownload"),
                                    BtnKind::Default,
                                    BtnSize::Middle,
                                    Some(Icon::ExternalLink),
                                )
                                .clicked()
                                {
                                    let _ = open::that_detached(&info.release_url);
                                }
                            }
                        } else if phase == "ready" {
                            if ant_button(
                                ui,
                                pal,
                                &t("components.updateInstall"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                install_req = true;
                            }
                            if ant_button(
                                ui,
                                pal,
                                &t("components.updateCancel"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                cancel_req = true;
                            }
                        } else if phase != "installing" {
                            if ant_button(
                                ui,
                                pal,
                                &t("components.updateCancel"),
                                BtnKind::Danger,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                cancel_req = true;
                            }
                        }
                    });
                });
            },
        );

        if !open && !matches!(phase, "downloading" | "verifying" | "installing") {
            self.update_overlay_open = false;
        }
        if close_req {
            self.update_overlay_open = false;
        }
        if retry_req {
            self.start_download(p.version);
        }
        if cancel_req {
            let tx = self.tx.clone();
            spawn(async move {
                let res = cancel_update().await;
                let _ = tx.send(GlobalMsg::CancelResult(res));
                repaint();
            });
        }
        if install_req {
            let tx = self.tx.clone();
            spawn(async move {
                if let Err(e) = install_update().await {
                    let _ = tx.send(GlobalMsg::InstallError(e));
                    repaint();
                }
            });
        }
    }

    fn show_refresh_logs_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.refresh_logs_open {
            return;
        }
        let pal = shared.palette;
        let is_key = self.refresh_logs_scope == "apikey";
        let scope_name = if is_key {
            t("accountTasks.taskScopeApiKey")
        } else {
            t("accountTasks.taskScopeAccount")
        };
        let subtitle = t_fmt(
            "accountTasks.taskLogSubtitle",
            &[("name", scope_name.as_str())],
        );

        let logs: Vec<RefreshTaskLog> = self
            .refresh_logs_cache
            .iter()
            .filter(|l| {
                if is_key {
                    l.kind == "apikey"
                } else {
                    l.kind != "apikey"
                }
            })
            .cloned()
            .collect();

        let acc_sched = account_scheduler_snapshot();
        let key_sched = key_scheduler_snapshot();

        let mut open = self.refresh_logs_open;
        let mut open_detail_id: Option<String> = None;

        modal_window(
            ctx,
            "global_refresh_logs",
            &t("accountTasks.taskLogTitle"),
            880.0,
            &mut open,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if chip_toggle(ui, pal, &t("settings.accountRefreshTitle"), !is_key).clicked() {
                        self.refresh_logs_scope = "account".to_string();
                        self.refresh_logs_clear_confirm = false;
                    }
                    if chip_toggle(ui, pal, &t("settings.apiKeyRefreshTitle"), is_key).clicked() {
                        self.refresh_logs_scope = "apikey".to_string();
                        self.refresh_logs_clear_confirm = false;
                    }
                    let log_count = logs.len().to_string();
                    ui.label(
                        RichText::new(format!(
                            "{subtitle} · {}",
                            t_fmt("accountTasks.taskLogTotal", &[("count", log_count.as_str())])
                        ))
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if self.refresh_logs_clear_confirm {
                            if solid_danger_button(
                                ui,
                                pal,
                                &t("common.confirm"),
                                BtnSize::Small,
                                None,
                                true,
                            )
                            .clicked()
                            {
                                let count = clear_refresh_task_logs(Some(&self.refresh_logs_scope));
                                self.refresh_logs_cache = get_refresh_task_logs();
                                self.refresh_logs_clear_confirm = false;
                                let c_str = count.to_string();
                                toast(
                                    "success",
                                    t_fmt(
                                        "accountTasks.clearedTaskLogs",
                                        &[("count", c_str.as_str())],
                                    ),
                                );
                            }
                            if ant_button(
                                ui,
                                pal,
                                &t("common.cancel"),
                                BtnKind::Default,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                self.refresh_logs_clear_confirm = false;
                            }
                        } else {
                            ui.add_enabled_ui(!logs.is_empty(), |ui| {
                                if ant_button(
                                    ui,
                                    pal,
                                    &t("common.clear"),
                                    BtnKind::Danger,
                                    BtnSize::Small,
                                    Some(Icon::Trash),
                                )
                                .clicked()
                                {
                                    self.refresh_logs_clear_confirm = true;
                                }
                            });
                        }

                        if ant_button(
                            ui,
                            pal,
                            &t("common.refresh"),
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.refresh_logs_cache = get_refresh_task_logs();
                        }
                    });
                });

                ui.add_space(10.0);
                let (dr, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().line_segment(
                    [dr.left_center(), dr.right_center()],
                    Stroke::new(1.0, pal.border_secondary),
                );
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("refresh_logs_scroll")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if logs.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    RichText::new(t("common.none"))
                                        .size(13.0)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(40.0);
                            });
                            return;
                        }

                        for log in &logs {
                            Frame::new()
                                .fill(pal.bg_block)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        ui.label(
                                            RichText::new(format_full_datetime(Some(
                                                log.started_at,
                                            )))
                                            .monospace()
                                            .size(12.0)
                                            .color(pal.text_muted),
                                        );
                                        ui.label(strong(kind_label(&log.kind), 12.5));
                                        if log.trigger == "auto" {
                                            ant_tag(
                                                ui,
                                                pal,
                                                &t("accountTasks.triggerAuto"),
                                                TagColor::Processing,
                                            );
                                        } else {
                                            ant_tag(
                                                ui,
                                                pal,
                                                &t("accountTasks.triggerManual"),
                                                TagColor::Purple,
                                            );
                                        }

                                        let unit = if is_key {
                                            "Key".to_string()
                                        } else {
                                            t("accountTasks.nounAccount")
                                        };
                                        ui.label(
                                            RichText::new(format!("{} {unit}", log.total))
                                                .size(12.0),
                                        );

                                        if !is_key && (log.kind == "key" || log.kind == "both") {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} {}/{}",
                                                    t("settings.skipExhaustedKey"),
                                                    log.key_count.ok,
                                                    log.key_count.fail
                                                ))
                                                .size(12.0),
                                            );
                                        }
                                        if log.kind == "usage"
                                            || log.kind == "both"
                                            || log.kind == "apikey"
                                        {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} {}/{}",
                                                    t("settings.skipExhaustedCredits"),
                                                    log.usage_count.ok,
                                                    log.usage_count.fail
                                                ))
                                                .size(12.0),
                                            );
                                        }

                                        ui.label(
                                            RichText::new(duration_label(log))
                                                .size(12.0)
                                                .color(pal.text_muted),
                                        );

                                        let (st_text, st_tag) = match log.status.as_str() {
                                            "running" => (
                                                format!(
                                                    "{} {}/{}",
                                                    t("accountTasks.statusRunning"),
                                                    log.success + log.failed,
                                                    log.total
                                                ),
                                                TagColor::Processing,
                                            ),
                                            "done" => (
                                                t("accountTasks.statusDone"),
                                                TagColor::Success,
                                            ),
                                            _ => (
                                                t("accountTasks.statusAborted"),
                                                TagColor::Warning,
                                            ),
                                        };
                                        ant_tag(ui, pal, &st_text, st_tag);

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                if ant_button(
                                                    ui,
                                                    pal,
                                                    &t("common.view"),
                                                    BtnKind::Link,
                                                    BtnSize::Small,
                                                    None,
                                                )
                                                .clicked()
                                                {
                                                    open_detail_id = Some(log.id.clone());
                                                }
                                                if log.status == "running" {
                                                    let can_abort = if is_key {
                                                        key_sched.running
                                                    } else if log.kind == "usage" {
                                                        acc_sched.usage_task.running
                                                    } else {
                                                        acc_sched.key_task.running
                                                    };
                                                    let aborting = if is_key {
                                                        key_sched.aborting
                                                    } else if log.kind == "usage" {
                                                        acc_sched.usage_task.aborting
                                                    } else {
                                                        acc_sched.key_task.aborting
                                                    };
                                                    if can_abort {
                                                        if aborting {
                                                            ui.label(
                                                                RichText::new(t(
                                                                    "accountTasks.aborting",
                                                                ))
                                                                .size(12.0)
                                                                .color(pal.text_muted),
                                                            );
                                                        } else if self
                                                            .refresh_logs_abort_confirm_id
                                                            .as_deref()
                                                            == Some(log.id.as_str())
                                                        {
                                                            if solid_danger_button(
                                                                ui,
                                                                pal,
                                                                &t("accountTasks.abortOk"),
                                                                BtnSize::Small,
                                                                None,
                                                                true,
                                                            )
                                                            .clicked()
                                                            {
                                                                if is_key {
                                                                    cancel_sync();
                                                                } else if log.kind == "usage" {
                                                                    cancel_task(AccountLane::Usage);
                                                                } else {
                                                                    cancel_task(AccountLane::Key);
                                                                }
                                                                self.refresh_logs_abort_confirm_id =
                                                                    None;
                                                                toast(
                                                                    "info",
                                                                    t("accountTasks.abortRequested"),
                                                                );
                                                            }
                                                            if ant_button(
                                                                ui,
                                                                pal,
                                                                &t("common.cancel"),
                                                                BtnKind::Default,
                                                                BtnSize::Small,
                                                                None,
                                                            )
                                                            .clicked()
                                                            {
                                                                self.refresh_logs_abort_confirm_id =
                                                                    None;
                                                            }
                                                        } else if ant_button(
                                                            ui,
                                                            pal,
                                                            &t("accountTasks.abort"),
                                                            BtnKind::Danger,
                                                            BtnSize::Small,
                                                            None,
                                                        )
                                                        .clicked()
                                                        {
                                                            self.refresh_logs_abort_confirm_id =
                                                                Some(log.id.clone());
                                                        }
                                                    }
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    });
            },
        );

        self.refresh_logs_open = open;
        if let Some(id) = open_detail_id {
            self.open_refresh_detail(id);
        }
    }

    fn show_refresh_detail_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let Some(ref log_id) = self.refresh_detail_id.clone() else {
            return;
        };
        let Some(log) = self
            .refresh_logs_cache
            .iter()
            .find(|l| l.id == *log_id)
            .cloned()
        else {
            self.refresh_detail_id = None;
            return;
        };

        let pal = shared.palette;
        let settings = get_settings();
        let is_apikey = log.kind == "apikey";
        let has_key_step = log.kind == "key" || log.kind == "both";
        let has_usage_step = log.kind == "usage" || log.kind == "both" || log.kind == "apikey";

        let total_items = log.items.len();
        let ok_count = log.items.iter().filter(|i| i.ok).count();
        let fail_count = total_items - ok_count;
        let kw = self.refresh_detail_search.trim().to_lowercase();

        let filtered: Vec<&RefreshTaskItem> = log
            .items
            .iter()
            .rev()
            .filter(|item| {
                if self.refresh_detail_filter == "ok" && !item.ok {
                    return false;
                }
                if self.refresh_detail_filter == "fail" && item.ok {
                    return false;
                }
                kw.is_empty() || item.email.to_lowercase().contains(&kw)
            })
            .collect();

        let title = format!(
            "{} · {} · {} · {}",
            t("accountTasks.refreshResultTitle"),
            kind_label(&log.kind),
            if log.trigger == "auto" {
                t("accountTasks.triggerAuto")
            } else {
                t("accountTasks.triggerManual")
            },
            format_full_datetime(Some(log.started_at))
        );

        let mut open = true;
        let mut clicked_err: Option<(String, String)> = None;
        let mut export_rows_data: Option<(XlsxSheet, String)> = None;

        modal_window(
            ctx,
            "global_refresh_detail",
            &title,
            880.0,
            &mut open,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add(
                        egui::TextEdit::singleline(&mut self.refresh_detail_search)
                            .hint_text(t("accountTasks.searchEmail"))
                            .desired_width(190.0),
                    );
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("{} {total_items}", t("common.all")),
                        self.refresh_detail_filter == "all",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "all";
                    }
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("{} {ok_count}", t("common.success")),
                        self.refresh_detail_filter == "ok",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "ok";
                    }
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("{} {fail_count}", t("common.failed")),
                        self.refresh_detail_filter == "fail",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "fail";
                    }

                    let (st_txt, st_tag) = match log.status.as_str() {
                        "running" => (t("accountTasks.statusRunning"), TagColor::Processing),
                        "done" => (t("accountTasks.statusDone"), TagColor::Success),
                        _ => (t("accountTasks.statusAborted"), TagColor::Warning),
                    };
                    ant_tag(ui, pal, &st_txt, st_tag);
                    let total_s = log.total.to_string();
                    ui.label(
                        RichText::new(t_fmt(
                            "accountTasks.plannedCount",
                            &[("count", total_s.as_str())],
                        ))
                        .size(12.0)
                        .color(pal.text_muted),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!filtered.is_empty() && !self.refresh_detail_exporting, |ui| {
                            if ant_button(
                                ui,
                                pal,
                                &if self.refresh_detail_exporting {
                                    t("common.loading")
                                } else {
                                    t("common.export")
                                },
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(Icon::Download),
                            )
                            .clicked()
                            {
                                let mut columns = vec![
                                    XlsxColumn {
                                        title: t("accountTasks.time"),
                                        width: Some(21.0),
                                        format: Some("datetime".to_string()),
                                        decimals: None,
                                    },
                                    XlsxColumn {
                                        title: t("common.email"),
                                        width: Some(36.0),
                                        format: None,
                                        decimals: None,
                                    },
                                ];
                                if has_key_step {
                                    columns.push(XlsxColumn {
                                        title: t("accountTasks.keyStep"),
                                        width: Some(10.0),
                                        format: None,
                                        decimals: None,
                                    });
                                    columns.push(XlsxColumn {
                                        title: t("accountTasks.keyStepFailReason"),
                                        width: Some(60.0),
                                        format: None,
                                        decimals: None,
                                    });
                                }
                                if has_usage_step {
                                    columns.push(XlsxColumn {
                                        title: t("accountTasks.usageStep"),
                                        width: Some(12.0),
                                        format: None,
                                        decimals: None,
                                    });
                                    columns.push(XlsxColumn {
                                        title: t("accountTasks.usageStepFailReason"),
                                        width: Some(60.0),
                                        format: None,
                                        decimals: None,
                                    });
                                }
                                let rows = filtered
                                    .iter()
                                    .map(|r| {
                                        let mut row = vec![
                                            Value::from(r.at),
                                            Value::String(r.email.clone()),
                                        ];
                                        if has_key_step {
                                            row.push(Value::String(step_status_text(r.key.as_ref())));
                                            row.push(Value::String(
                                                r.key
                                                    .as_ref()
                                                    .and_then(|s| s.error.clone())
                                                    .unwrap_or_default(),
                                            ));
                                        }
                                        if has_usage_step {
                                            row.push(Value::String(step_status_text(
                                                r.usage.as_ref(),
                                            )));
                                            row.push(Value::String(
                                                r.usage
                                                    .as_ref()
                                                    .and_then(|s| s.error.clone())
                                                    .unwrap_or_default(),
                                            ));
                                        }
                                        row
                                    })
                                    .collect();
                                let sheet = XlsxSheet {
                                    name: t("accountTasks.refreshResultTitle"),
                                    columns,
                                    rows,
                                };
                                let filename = format!(
                                    "kiro-refresh-{}-{}.xlsx",
                                    log.kind,
                                    export_stamp()
                                );
                                export_rows_data = Some((sheet, filename));
                            }
                        });
                    });
                });

                ui.add_space(10.0);
                let (dr, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().line_segment(
                    [dr.left_center(), dr.right_center()],
                    Stroke::new(1.0, pal.border_secondary),
                );
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("refresh_detail_scroll")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if filtered.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(36.0);
                                ui.label(RichText::new(t("common.none")).color(pal.text_muted));
                                ui.add_space(36.0);
                            });
                            return;
                        }

                        for item in &filtered {
                            let label = mask_item_label(&item.email, is_apikey, &settings);
                            Frame::new()
                                .fill(pal.bg_block)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(12, 7))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        ui.label(
                                            RichText::new(format_full_datetime(Some(item.at)))
                                                .monospace()
                                                .size(11.5)
                                                .color(pal.text_muted),
                                        );
                                        ui.label(strong(&label, 12.5));

                                        if has_key_step {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}:",
                                                    t("settings.skipExhaustedKey")
                                                ))
                                                .size(12.0)
                                                .color(pal.text_muted),
                                            );
                                            render_step_cell(
                                                ui,
                                                pal,
                                                item.key.as_ref(),
                                                &label,
                                                &mut clicked_err,
                                            );
                                        }
                                        if has_usage_step {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}:",
                                                    t("settings.skipExhaustedCredits")
                                                ))
                                                .size(12.0)
                                                .color(pal.text_muted),
                                            );
                                            render_step_cell(
                                                ui,
                                                pal,
                                                item.usage.as_ref(),
                                                &label,
                                                &mut clicked_err,
                                            );
                                        }
                                    });
                                });
                            ui.add_space(5.0);
                        }
                    });
            },
        );

        if !open {
            self.refresh_detail_id = None;
            self.refresh_detail_error_view = None;
        }
        if let Some(pair) = clicked_err {
            self.refresh_detail_error_view = Some(pair);
        }
        if let Some((sheet, filename)) = export_rows_data {
            self.refresh_detail_exporting = true;
            let tx = self.tx.clone();
            spawn(async move {
                let res = export_to_xlsx(&sheet, &filename)
                    .await
                    .map(|v| v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false));
                let _ = tx.send(GlobalMsg::ExportDone(res));
                repaint();
            });
        }

        // Full error viewer modal
        if let Some((who, err_text)) = self.refresh_detail_error_view.clone() {
            let mut err_open = true;
            modal_window(
                ctx,
                "global_refresh_error_detail",
                &format!("{} · {who}", t("common.details")),
                580.0,
                &mut err_open,
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("refresh_err_text_scroll")
                        .max_height(280.0)
                        .show(ui, |ui| {
                            let mut ro = err_text.as_str();
                            ui.add(
                                egui::TextEdit::multiline(&mut ro)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ant_button(
                                ui,
                                pal,
                                &t("common.copy"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Copy),
                            )
                            .clicked()
                            {
                                match copy_to_clipboard(&err_text) {
                                    Ok(()) => toast("success", t("common.copied")),
                                    Err(e) => toast("error", e),
                                }
                            }
                            if ant_button(
                                ui,
                                pal,
                                &t("common.close"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                self.refresh_detail_error_view = None;
                            }
                        });
                    });
                },
            );
            if !err_open {
                self.refresh_detail_error_view = None;
            }
        }
    }
}

fn version_chip(ui: &mut egui::Ui, text: &str, fill: Color32, fg: Color32) {
    let font = FontId::proportional(13.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let w = galley.size().x + 20.0;
    let h = 24.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
}

fn ant_progress_bar(ui: &mut egui::Ui, pal: &ThemePalette, frac: f32, fill_color: Color32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let pct_text = format!("{:.0}%", (frac * 100.0).clamp(0.0, 100.0));
        let bar_w = (ui.available_width() - 44.0).max(80.0);
        let h = 10.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(bar_w, h), Sense::hover());
        let radius = CornerRadius::same(5);
        ui.painter().rect_filled(rect, radius, pal.bar_off);
        if frac > 0.0 {
            let fw = (rect.width() * frac.clamp(0.0, 1.0)).max(h.min(rect.width()));
            let frect = Rect::from_min_size(rect.min, Vec2::new(fw, rect.height()));
            ui.painter().rect_filled(frect, radius, fill_color);
        }
        ui.label(
            RichText::new(pct_text)
                .size(12.5)
                .color(pal.text_secondary),
        );
    });
}

fn stat_cell(ui: &mut egui::Ui, pal: &ThemePalette, label: &str, value: &str) {
    Frame::new()
        .fill(pal.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(label).size(12.0).color(pal.text_muted));
            ui.add_space(2.0);
            ui.label(strong(value, 13.0).monospace().color(pal.text_primary));
        });
}

fn hash_row(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    hash: &str,
    color: Color32,
    copied_key: &'static str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.add_sized(
            [64.0, 18.0],
            egui::Label::new(RichText::new(label).size(12.0).color(pal.text_muted)),
        );
        let resp = ui
            .add(
                egui::Button::new(RichText::new(hash).monospace().size(11.5).color(color))
                    .frame(false),
            )
            .on_hover_text(t("accountTasks.clickToCopy"));
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            match copy_to_clipboard(hash) {
                Ok(()) => toast("success", t(copied_key)),
                Err(e) => toast("error", e),
            }
        }
    });
}

fn strip_download_section(notes: &str) -> String {
    for marker in ["## 📦 下载", "## 下载", "# 📦 下载", "# 下载"] {
        if let Some(pos) = notes.find(marker) {
            return notes[..pos].trim_end_matches(['-', '\n', '\r', ' ']).to_string();
        }
    }
    notes.trim().to_string()
}

fn kind_label(kind: &str) -> String {
    match kind {
        "key" => t("accountTasks.kindKey"),
        "usage" => t("accountTasks.kindUsage"),
        "both" => t("accountTasks.kindBoth"),
        "apikey" => t("accountTasks.kindApiKey"),
        _ => t("accountTasks.taskLogTitle"),
    }
}

fn duration_label(log: &RefreshTaskLog) -> String {
    let end = log.finished_at.or_else(|| {
        if log.status == "running" {
            Some(now_ms())
        } else {
            None
        }
    });
    let Some(e) = end else {
        return "-".to_string();
    };
    let secs = ((e - log.started_at) / 1000).max(0);
    if secs < 60 {
        let s = secs.to_string();
        t_fmt("accountTasks.durationSeconds", &[("seconds", s.as_str())])
    } else if secs < 3600 {
        let m = (secs / 60).to_string();
        let s = (secs % 60).to_string();
        t_fmt(
            "accountTasks.durationMinutes",
            &[("minutes", m.as_str()), ("seconds", s.as_str())],
        )
    } else {
        let h = (secs / 3600).to_string();
        let m = ((secs % 3600) / 60).to_string();
        t_fmt(
            "accountTasks.durationHours",
            &[("hours", h.as_str()), ("minutes", m.as_str())],
        )
    }
}

fn step_status_text(step: Option<&RefreshStepResult>) -> String {
    match step {
        None => "-".to_string(),
        Some(s) if s.ok => t("common.success"),
        Some(_) => t("common.failed"),
    }
}

fn mask_item_label(
    raw: &str,
    is_apikey: bool,
    settings: &crate::types::AppSettings,
) -> String {
    if !settings.privacy_mode {
        return raw.to_string();
    }
    if !is_apikey {
        let mask_acc_email = settings
            .account_privacy_fields
            .iter()
            .any(|f| f == "email");
        return display_email(raw, mask_acc_email);
    }
    if raw.contains('@') {
        let mask_key_email = settings.key_privacy_fields.iter().any(|f| f == "email");
        display_email(raw, mask_key_email)
    } else {
        let mask_key_val = settings.key_privacy_fields.iter().any(|f| f == "apiKey");
        display_key(raw, mask_key_val)
    }
}

fn render_step_cell(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    step: Option<&RefreshStepResult>,
    who: &str,
    clicked_err: &mut Option<(String, String)>,
) {
    let Some(s) = step else {
        ui.label(RichText::new("-").size(12.0).color(pal.text_muted));
        return;
    };
    if s.ok {
        ui.label(
            RichText::new(t("common.success"))
                .size(12.0)
                .color(pal.success),
        );
    } else {
        let fallback = t("common.failed");
        let err = s.error.as_deref().unwrap_or(fallback.as_str());
        let preview: String = err.chars().take(48).collect();
        let preview = if err.chars().count() > 48 {
            format!("{preview}…")
        } else {
            preview
        };
        if ui
            .add(
                egui::Button::new(RichText::new(preview).size(12.0).color(pal.danger))
                    .frame(false),
            )
            .on_hover_text(format!("{err}\n({})", t("accountTasks.clickToViewFull")))
            .clicked()
        {
            *clicked_err = Some((who.to_string(), err.to_string()));
        }
    }
}
