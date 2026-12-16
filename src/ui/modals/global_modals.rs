use crate::accounts::refresh_log::{clear_refresh_task_logs, get_refresh_task_logs};
use crate::accounts::scheduler::{
    cancel_task, scheduler_snapshot as account_scheduler_snapshot, AccountLane,
};
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_xlsx;
use crate::gateway::scheduler::{cancel_sync, scheduler_snapshot as key_scheduler_snapshot};
use crate::runtime::spawn;
use crate::store::{get_settings, set_settings};
use crate::types::{
    RefreshStepResult, RefreshTaskItem, RefreshTaskLog, UpdateCheckResult, UpdateProgress,
    XlsxColumn, XlsxSheet,
};
use crate::ui::helpers::{
    copy_to_clipboard, display_email, display_key, format_bytes, format_full_datetime,
};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::widgets::{badge_pill, chip_toggle, modal_window};
use crate::updater::check_for_update;
use crate::updater::installer::{
    cancel_update, download_update, get_update_progress, install_update,
};
use crate::utils::now_ms;
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke};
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
                    toast("error", format!("安装失败：{e}"));
                }
                GlobalMsg::ExportDone(res) => {
                    self.refresh_detail_exporting = false;
                    match res {
                        Ok(true) => toast("success", "刷新结果已导出"),
                        Ok(false) => {}
                        Err(e) => toast("error", format!("导出失败：{e}")),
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

        modal_window(ctx, "global_close_confirm", "关闭窗口", 430.0, &mut open, |ui| {
            ui.label("关闭窗口后要如何处理？");
            ui.add_space(4.0);
            ui.label(
                RichText::new("可以在「设置 - 系统托盘」里固定这个行为，不再每次询问。")
                    .size(12.0)
                    .color(pal.text_muted),
            );
            ui.add_space(8.0);
            ui.checkbox(&mut self.close_remember, "记住我的选择（不再询问）");
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("最小化到托盘").color(Color32::WHITE),
                            )
                            .fill(pal.primary),
                        )
                        .clicked()
                    {
                        choice = Some("minimize");
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("退出程序").color(Color32::WHITE))
                                .fill(pal.danger),
                        )
                        .clicked()
                    {
                        choice = Some("quit");
                    }
                    if ui.button("取消").clicked() {
                        choice = Some("cancel");
                    }
                });
            });
        });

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
            "退出 Kiro Manager Lite",
            420.0,
            &mut open,
            |ui| {
                ui.label("退出后自动刷新与 IDE 主动续期都会停止，托盘图标也会一起关闭。");
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("退出").color(Color32::WHITE))
                                    .fill(pal.danger),
                            )
                            .clicked()
                        {
                            quit_now = true;
                        }
                        if ui.button("取消").clicked() {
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
            "发现新版本",
            640.0,
            &mut open,
            |ui| {
                if self.update_checking {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label("正在检查更新…");
                        ui.add_space(12.0);
                    });
                    return;
                }
                if let Some(ref err) = self.update_check_error {
                    ui.label(RichText::new(format!("检查更新失败：{err}")).color(pal.danger));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("重试").clicked() {
                            self.update_info = None;
                            self.update_check_error = None;
                            self.open_update();
                        }
                        if ui.button("关闭").clicked() {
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
                        ui.label(
                            RichText::new("✓ 当前已是最新版本")
                                .size(15.0)
                                .strong()
                                .color(pal.success),
                        );
                        ui.label(
                            RichText::new(format!("当前版本 v{}", info.current))
                                .color(pal.text_muted),
                        );
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("关闭").clicked() {
                                close_req = true;
                            }
                        });
                    });
                    return;
                }

                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("🚀 有新版本可以更新")
                            .size(16.0)
                            .strong()
                            .color(pal.primary),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let avail = ui.available_width();
                        ui.add_space(((avail - 160.0) * 0.5).max(0.0));
                        badge_pill(ui, &format!("v{}", info.current), pal.text_muted);
                        ui.label("→");
                        badge_pill(ui, &format!("v{}", info.latest), pal.primary);
                    });
                    if !info.published_at.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "发布于 {}",
                                info.published_at.chars().take(10).collect::<String>()
                            ))
                            .size(12.0)
                            .color(pal.text_muted),
                        );
                    }
                });

                let notes = strip_download_section(&info.notes);
                if !notes.is_empty() {
                    ui.add_space(10.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.label(RichText::new("更新说明").size(12.0).color(pal.text_muted));
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt("update_notes_scroll")
                                .max_height(260.0)
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(notes);
                                });
                        });
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("🌐 在 GitHub 查看发布页").clicked() {
                        let _ = open::that_detached(&info.release_url);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("⬇ 开始更新").color(Color32::WHITE),
                                )
                                .fill(pal.primary),
                            )
                            .clicked()
                        {
                            start_download = true;
                        }
                        if ui.button("稍后再说").clicked() {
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
            "downloading" => "正在下载更新",
            "verifying" => "正在校验安装包",
            "ready" => "下载完成",
            "installing" => "正在启动安装程序",
            "error" => "更新失败",
            "canceled" => "已取消更新",
            _ => "准备更新",
        };

        let mut open = self.update_overlay_open;
        let mut cancel_req = false;
        let mut install_req = false;
        let mut retry_req = false;
        let mut close_req = false;

        modal_window(
            ctx,
            "global_update_progress",
            phase_title,
            520.0,
            &mut open,
            |ui| {
                let sub = if p.file_name.is_empty() {
                    format!("v{}", p.version)
                } else {
                    format!("v{} · {}", p.version, p.file_name)
                };
                ui.label(RichText::new(sub).size(12.5).color(pal.text_muted));
                ui.add_space(8.0);

                let frac = if phase == "ready" || phase == "installing" {
                    1.0
                } else if p.total > 0 {
                    (p.received as f32 / p.total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(egui::ProgressBar::new(frac).show_percentage());
                ui.add_space(10.0);

                let eta = if phase == "downloading" && p.speed > 0.0 && p.total > 0 {
                    let secs = ((p.total.saturating_sub(p.received)) as f64 / p.speed).round() as u64;
                    if secs < 60 {
                        format!("约 {secs} 秒")
                    } else {
                        format!("约 {} 分钟", (secs + 59) / 60)
                    }
                } else {
                    "-".to_string()
                };

                let total_str = if p.total > 0 {
                    format_bytes(p.total)
                } else {
                    "获取中…".to_string()
                };
                let speed_str = if phase == "downloading" && p.speed > 0.0 {
                    format!("{}/s", format_bytes(p.speed as u64))
                } else {
                    "-".to_string()
                };
                let received_str = format_bytes(p.received);
                ui.columns(4, |cols| {
                    stat_cell(&mut cols[0], pal, "总大小", &total_str);
                    stat_cell(&mut cols[1], pal, "已下载", &received_str);
                    stat_cell(&mut cols[2], pal, "速度", &speed_str);
                    stat_cell(&mut cols[3], pal, "剩余", &eta);
                });

                if let (Some(actual), Some(expected)) =
                    (p.actual_sha256.as_deref(), p.expected_sha256.as_deref())
                {
                    let matched = actual.eq_ignore_ascii_case(expected);
                    ui.add_space(10.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("SHA-256 校验").strong().size(12.0));
                                if matched {
                                    badge_pill(ui, "一致", pal.success);
                                } else {
                                    badge_pill(ui, "不一致", pal.danger);
                                }
                            });
                            ui.add_space(4.0);
                            hash_row(ui, "GitHub", expected, pal.text_primary);
                            hash_row(
                                ui,
                                "本地文件",
                                actual,
                                if matched { pal.text_primary } else { pal.danger },
                            );
                        });
                }

                ui.add_space(10.0);
                match phase {
                    "error" => {
                        let err = p.error.as_deref().unwrap_or("更新失败");
                        ui.label(RichText::new(err).color(pal.danger));
                    }
                    "ready" => {
                        let hint = if cfg!(target_os = "macos") {
                            "点击「安装并重启」后本应用会先退出，再打开系统安装器；按向导装完关闭安装器，应用会自动重新打开。"
                        } else if cfg!(target_os = "windows") {
                            "点击「安装并重启」后本应用会先退出，再打开安装向导；装完在最后一页勾选运行即可。"
                        } else {
                            "点击「安装并重启」后本应用会先退出，用新版本替换当前的 AppImage 并自动重新启动。"
                        };
                        ui.label(RichText::new(hint).size(12.5).color(pal.text_muted));
                    }
                    "installing" => {
                        ui.label(
                            RichText::new("本应用正在退出，请稍候…")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    "verifying" => {
                        ui.label(
                            RichText::new("正在核对安装包的 sha256，确保文件完整、未被篡改。")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    _ => {}
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if phase == "error" {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("重试").color(Color32::WHITE),
                                    )
                                    .fill(pal.primary),
                                )
                                .clicked()
                            {
                                retry_req = true;
                            }
                            if ui.button("关闭").clicked() {
                                close_req = true;
                            }
                            if let Some(ref info) = self.update_info {
                                if ui.button("手动下载").clicked() {
                                    let _ = open::that_detached(&info.release_url);
                                }
                            }
                        } else if phase == "ready" {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("安装并重启").color(Color32::WHITE),
                                    )
                                    .fill(pal.primary),
                                )
                                .clicked()
                            {
                                install_req = true;
                            }
                            if ui.button("取消更新").clicked() {
                                cancel_req = true;
                            }
                        } else if phase != "installing" {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("取消更新").color(pal.danger),
                                    ),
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
        let subtitle = if is_key {
            "保留最近 30 次 API Key 刷新任务"
        } else {
            "保留最近 30 次账号刷新任务"
        };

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
            "📋 刷新任务管理",
            860.0,
            &mut open,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if chip_toggle(ui, pal, "账号刷新", !is_key).clicked() {
                        self.refresh_logs_scope = "account".to_string();
                        self.refresh_logs_clear_confirm = false;
                    }
                    if chip_toggle(ui, pal, "API Key 刷新", is_key).clicked() {
                        self.refresh_logs_scope = "apikey".to_string();
                        self.refresh_logs_clear_confirm = false;
                    }
                    ui.label(
                        RichText::new(format!("{subtitle} · 共 {} 条", logs.len()))
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.refresh_logs_clear_confirm {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("确认清空").color(Color32::WHITE),
                                    )
                                    .fill(pal.danger),
                                )
                                .clicked()
                            {
                                let count = clear_refresh_task_logs(Some(&self.refresh_logs_scope));
                                self.refresh_logs_cache = get_refresh_task_logs();
                                self.refresh_logs_clear_confirm = false;
                                toast("success", format!("已清空 {count} 条任务日志"));
                            }
                            if ui.button("取消").clicked() {
                                self.refresh_logs_clear_confirm = false;
                            }
                        } else if ui
                            .add_enabled(
                                !logs.is_empty(),
                                egui::Button::new(RichText::new("🗑 清空").color(pal.danger)),
                            )
                            .clicked()
                        {
                            self.refresh_logs_clear_confirm = true;
                        }

                        if ui.button("↻ 刷新").clicked() {
                            self.refresh_logs_cache = get_refresh_task_logs();
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .id_salt("refresh_logs_scroll")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if logs.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    RichText::new("暂无刷新任务记录").color(pal.text_muted),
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
                                .inner_margin(Margin::symmetric(10, 7))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format_full_datetime(Some(
                                                log.started_at,
                                            )))
                                            .monospace()
                                            .size(12.0)
                                            .color(pal.text_muted),
                                        );
                                        ui.label(
                                            RichText::new(kind_label(&log.kind))
                                                .strong()
                                                .size(12.5),
                                        );
                                        badge_pill(
                                            ui,
                                            if log.trigger == "auto" {
                                                "自动"
                                            } else {
                                                "手动"
                                            },
                                            if log.trigger == "auto" {
                                                pal.info
                                            } else {
                                                pal.primary
                                            },
                                        );

                                        let unit = if is_key { "Key" } else { "账号" };
                                        ui.label(
                                            RichText::new(format!("{} {unit}", log.total))
                                                .size(12.0),
                                        );

                                        if !is_key && (log.kind == "key" || log.kind == "both") {
                                            ui.label(
                                                RichText::new(format!(
                                                    "密钥 {}/{}",
                                                    log.key_count.ok, log.key_count.fail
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
                                                    "用量 {}/{}",
                                                    log.usage_count.ok, log.usage_count.fail
                                                ))
                                                .size(12.0),
                                            );
                                        }

                                        ui.label(
                                            RichText::new(duration_label(log))
                                                .size(12.0)
                                                .color(pal.text_muted),
                                        );

                                        let (st_text, st_col) = match log.status.as_str() {
                                            "running" => (
                                                format!(
                                                    "进行中 {}/{}",
                                                    log.success + log.failed,
                                                    log.total
                                                ),
                                                pal.info,
                                            ),
                                            "done" => ("已完成".to_string(), pal.success),
                                            _ => ("已中止".to_string(), pal.warning),
                                        };
                                        badge_pill(ui, &st_text, st_col);

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("查看").clicked() {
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
                                                                RichText::new("正在终止…")
                                                                    .size(11.5)
                                                                    .color(pal.text_muted),
                                                            );
                                                        } else if self
                                                            .refresh_logs_abort_confirm_id
                                                            .as_deref()
                                                            == Some(log.id.as_str())
                                                        {
                                                            if ui
                                                                .add(
                                                                    egui::Button::new(
                                                                        RichText::new("确认终止")
                                                                            .size(11.5)
                                                                            .color(Color32::WHITE),
                                                                    )
                                                                    .fill(pal.danger),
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
                                                                    "已请求终止，等手上的请求返回后停止",
                                                                );
                                                            }
                                                            if ui.small_button("取消").clicked() {
                                                                self.refresh_logs_abort_confirm_id =
                                                                    None;
                                                            }
                                                        } else if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("中止")
                                                                        .size(11.5)
                                                                        .color(pal.danger),
                                                                ),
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
                            ui.add_space(4.0);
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
            "刷新结果 · {} · {} · {}",
            kind_label(&log.kind),
            if log.trigger == "auto" {
                "自动"
            } else {
                "手动"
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
                    ui.add(
                        egui::TextEdit::singleline(&mut self.refresh_detail_search)
                            .hint_text("搜索邮箱")
                            .desired_width(190.0),
                    );
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("全部 {total_items}"),
                        self.refresh_detail_filter == "all",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "all";
                    }
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("成功 {ok_count}"),
                        self.refresh_detail_filter == "ok",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "ok";
                    }
                    if chip_toggle(
                        ui,
                        pal,
                        &format!("失败 {fail_count}"),
                        self.refresh_detail_filter == "fail",
                    )
                    .clicked()
                    {
                        self.refresh_detail_filter = "fail";
                    }

                    let (st_txt, st_col) = match log.status.as_str() {
                        "running" => ("进行中", pal.info),
                        "done" => ("已完成", pal.success),
                        _ => ("已中止", pal.warning),
                    };
                    badge_pill(ui, st_txt, st_col);
                    ui.label(
                        RichText::new(format!("计划 {} 个", log.total))
                            .size(12.0)
                            .color(pal.text_muted),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(if self.refresh_detail_exporting {
                            "导出中…"
                        } else {
                            "⬇ 导出 Excel"
                        });
                        if ui
                            .add_enabled(!filtered.is_empty() && !self.refresh_detail_exporting, btn)
                            .clicked()
                        {
                            let mut columns = vec![
                                XlsxColumn {
                                    title: "时间".to_string(),
                                    width: Some(21.0),
                                    format: Some("datetime".to_string()),
                                    decimals: None,
                                },
                                XlsxColumn {
                                    title: "邮箱".to_string(),
                                    width: Some(36.0),
                                    format: None,
                                    decimals: None,
                                },
                            ];
                            if has_key_step {
                                columns.push(XlsxColumn {
                                    title: "密钥刷新".to_string(),
                                    width: Some(10.0),
                                    format: None,
                                    decimals: None,
                                });
                                columns.push(XlsxColumn {
                                    title: "密钥刷新失败原因".to_string(),
                                    width: Some(60.0),
                                    format: None,
                                    decimals: None,
                                });
                            }
                            if has_usage_step {
                                columns.push(XlsxColumn {
                                    title: "用量积分刷新".to_string(),
                                    width: Some(12.0),
                                    format: None,
                                    decimals: None,
                                });
                                columns.push(XlsxColumn {
                                    title: "用量积分刷新失败原因".to_string(),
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
                                        row.push(Value::String(step_status_text(r.usage.as_ref())));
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
                                name: "刷新结果".to_string(),
                                columns,
                                rows,
                            };
                            let filename =
                                format!("kiro-refresh-{}-{}.xlsx", log.kind, export_stamp());
                            export_rows_data = Some((sheet, filename));
                        }
                    });
                });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                egui::ScrollArea::vertical()
                    .id_salt("refresh_detail_scroll")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if filtered.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(36.0);
                                ui.label(RichText::new("暂无匹配结果").color(pal.text_muted));
                                ui.add_space(36.0);
                            });
                            return;
                        }

                        for item in &filtered {
                            let label = mask_item_label(&item.email, is_apikey, &settings);
                            Frame::new()
                                .fill(pal.bg_block)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format_full_datetime(Some(item.at)))
                                                .monospace()
                                                .size(11.5)
                                                .color(pal.text_muted),
                                        );
                                        ui.label(RichText::new(&label).strong().size(12.5));

                                        if has_key_step {
                                            ui.label(
                                                RichText::new("密钥:")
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
                                                RichText::new("用量:")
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
                            ui.add_space(4.0);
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
                &format!("失败详情 · {who}"),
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
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("复制错误").color(Color32::WHITE),
                                    )
                                    .fill(pal.primary),
                                )
                                .clicked()
                            {
                                match copy_to_clipboard(&err_text) {
                                    Ok(()) => toast("success", "已复制错误信息"),
                                    Err(e) => toast("error", e),
                                }
                            }
                            if ui.button("关闭").clicked() {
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

fn stat_cell(
    ui: &mut egui::Ui,
    pal: &crate::ui::theme::ThemePalette,
    label: &str,
    value: &str,
) {
    Frame::new()
        .fill(pal.bg_block)
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(label).size(11.0).color(pal.text_muted));
            ui.label(RichText::new(value).monospace().size(12.5).strong());
        });
}

fn hash_row(ui: &mut egui::Ui, label: &str, hash: &str, color: Color32) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(label).size(11.5));
        if ui
            .add(
                egui::Button::new(RichText::new(hash).monospace().size(11.0).color(color))
                    .frame(false),
            )
            .on_hover_text("点击复制 SHA-256")
            .clicked()
        {
            match copy_to_clipboard(hash) {
                Ok(()) => toast("success", format!("{label} SHA-256 已复制")),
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

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "key" => "刷新密钥",
        "usage" => "刷新用量与积分",
        "both" => "刷新密钥与用量积分",
        "apikey" => "刷新 API Key 用量与积分",
        _ => "刷新任务",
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
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分 {} 秒", secs / 60, secs % 60)
    } else {
        format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60)
    }
}

fn step_status_text(step: Option<&RefreshStepResult>) -> String {
    match step {
        None => "-".to_string(),
        Some(s) if s.ok => "成功".to_string(),
        Some(_) => "失败".to_string(),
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
    pal: &crate::ui::theme::ThemePalette,
    step: Option<&RefreshStepResult>,
    who: &str,
    clicked_err: &mut Option<(String, String)>,
) {
    let Some(s) = step else {
        ui.label(RichText::new("-").size(12.0).color(pal.text_muted));
        return;
    };
    if s.ok {
        ui.label(RichText::new("成功").size(12.0).color(pal.success));
    } else {
        let err = s.error.as_deref().unwrap_or("失败");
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
            .on_hover_text(format!("{err}\n（点击查看完整内容）"))
            .clicked()
        {
            *clicked_err = Some((who.to_string(), err.to_string()));
        }
    }
}
