// 关于视图：品牌横幅、版本信息、关于本应用、主要功能、作者、赞助支持、致谢与许可、检查更新弹窗
use crate::events::{repaint, toast, AppEvent};
use crate::export::reveal_exported;
use crate::i18n::{t, t_fmt, tr};
use crate::logging::get_log_dir;
use crate::runtime::spawn;
use crate::store::{get_backup_dir, get_data_dir, get_store_path};
use crate::types::{UpdateCheckResult, UpdateProgress};
use crate::ui::helpers::{copy_to_clipboard, format_bytes};
use crate::ui::icons::{draw_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_tag, modal_window, section_card, strong, BtnKind, BtnSize,
};
use crate::updater::installer::{
    cancel_update, download_update, get_update_progress, install_update,
};
use crate::updater::{check_for_update, UPDATE_REPO};
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Shadow,
    Stroke, Vec2,
};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

static APP_LOGO_PNG: &[u8] = include_bytes!("../../../resources/icons/kiro-logo.png");

const REPO_URL: &str = "https://github.com/lucks-cloud/kiro-manager-lite";
const AUTHOR_URL: &str = "https://github.com/lucks-cloud";

const FEATURE_KEYS: [(&str, &str); 18] = [
    ("app.featureAccountsName", "app.featureAccountsDesc"),
    ("app.featureKeysName", "app.featureKeysDesc"),
    ("app.featureGroupsName", "app.featureGroupsDesc"),
    ("app.featureQuickLoginName", "app.featureQuickLoginDesc"),
    ("app.featureRefreshName", "app.featureRefreshDesc"),
    ("app.featureChatTestName", "app.featureChatTestDesc"),
    ("app.featureSubscriptionName", "app.featureSubscriptionDesc"),
    ("app.featureProxyName", "app.featureProxyDesc"),
    ("app.featureClientsName", "app.featureClientsDesc"),
    ("app.featureGatewayName", "app.featureGatewayDesc"),
    ("app.featureUsageName", "app.featureUsageDesc"),
    ("app.featureImportExportName", "app.featureImportExportDesc"),
    ("app.featureToolsName", "app.featureToolsDesc"),
    ("app.featurePrivacyName", "app.featurePrivacyDesc"),
    ("app.featureLogsName", "app.featureLogsDesc"),
    ("app.featureSettingsName", "app.featureSettingsDesc"),
    ("app.featureUpdateName", "app.featureUpdateDesc"),
    ("app.featureDesktopName", "app.featureDesktopDesc"),
];

const CREDITS: [(&str, &str, &str); 6] = [
    ("Kiro-account-manager", "https://github.com/chaogei/Kiro-account-manager", "app.creditAccountManager"),
    ("Kiro-Go", "https://github.com/Quorinex/Kiro-Go", "app.creditKiroGo"),
    ("kiro.rs", "https://github.com/hank9999/kiro.rs", "app.creditKiroRs"),
    ("new-api", "https://github.com/QuantumNous/new-api", "app.creditNewApi"),
    ("sub2api", "https://github.com/touwaeriol/sub2api", "app.creditSub2api"),
    ("Kiro", "https://github.com/kirodotdev/Kiro", "app.creditKiro"),
];

enum AboutMsg {
    Checked(Result<UpdateCheckResult, String>),
    DownloadFinished(Result<UpdateProgress, String>),
    Canceled(Result<UpdateProgress, String>),
    InstallError(String),
}

pub struct AboutViewState {
    logo_tex: Option<egui::TextureHandle>,
    logo_loaded: bool,

    checking: bool,
    check_open: bool,
    group_open: bool,
    check_result: Option<UpdateCheckResult>,
    check_error: Option<String>,
    progress: UpdateProgress,

    tx: Sender<AboutMsg>,
    rx: Receiver<AboutMsg>,
}

impl Default for AboutViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            logo_tex: None,
            logo_loaded: false,
            checking: false,
            check_open: false,
            group_open: false,
            check_result: None,
            check_error: None,
            progress: get_update_progress(),
            tx,
            rx,
        }
    }
}

impl AboutViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        if let AppEvent::UpdateProgress(p) = event {
            self.progress = p.clone();
        }
    }

    fn ensure_logo(&mut self, ctx: &egui::Context) {
        if self.logo_loaded {
            return;
        }
        self.logo_loaded = true;
        self.logo_tex = image::load_from_memory(APP_LOGO_PNG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("about_kiro_logo", ci, egui::TextureOptions::LINEAR)
        });
    }

    fn drain_messages(&mut self, shared: &mut UiShared<'_>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                AboutMsg::Checked(res) => {
                    self.checking = false;
                    match res {
                        Ok(r) => {
                            let has_upd = r.has_update;
                            self.check_result = Some(r);
                            self.check_error = None;
                            if has_upd {
                                self.check_open = false;
                                shared.push(UiAction::OpenUpdateModal);
                            }
                        }
                        Err(e) => {
                            self.check_error = Some(e);
                        }
                    }
                }
                AboutMsg::DownloadFinished(res) => match res {
                    Ok(p) => self.progress = p,
                    Err(e) => toast("error", format!("下载失败：{e}")),
                },
                AboutMsg::Canceled(res) => match res {
                    Ok(p) => {
                        self.progress = p;
                        toast("info", "已取消更新下载");
                    }
                    Err(e) => toast("error", e),
                },
                AboutMsg::InstallError(e) => {
                    toast("error", format!("安装失败：{e}"));
                }
            }
        }
    }

    fn start_check(&mut self, open_modal: bool) {
        if self.checking {
            return;
        }
        self.checking = true;
        self.check_error = None;
        if open_modal {
            self.check_open = true;
        }
        let tx = self.tx.clone();
        spawn(async move {
            let res = check_for_update().await;
            let _ = tx.send(AboutMsg::Checked(res));
            repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        self.ensure_logo(ui.ctx());
        self.drain_messages(shared);
        let pal = shared.palette;
        let app_ver = env!("CARGO_PKG_VERSION");

        // 1. 头部品牌横幅（纯平面卡片，无光晕与渐变蒙层）
        Frame::new()
            .fill(pal.bg_card)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(12))
            .shadow(Shadow::NONE)
            .inner_margin(Margin::symmetric(24, 36))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let glow_clip = ui.max_rect().expand2(vec2(24.0, 36.0));
                if ui.is_rect_visible(glow_clip) {
                    let gp = ui.painter().with_clip_rect(glow_clip);
                    let c = pos2(glow_clip.max.x - 64.0, glow_clip.min.y + 24.0);
                    for (rad, alpha) in [(168.0, 4u8), (118.0, 6), (72.0, 8)] {
                        gp.circle_filled(
                            c,
                            rad,
                            Color32::from_rgba_unmultiplied(
                                pal.primary.r(),
                                pal.primary.g(),
                                pal.primary.b(),
                                if pal.is_dark { alpha + 4 } else { alpha },
                            ),
                        );
                    }
                }
                ui.vertical_centered(|ui| {
                    if let Some(ref tex) = self.logo_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(72.0))
                                .corner_radius(CornerRadius::same(18)),
                        );
                        ui.add_space(16.0);
                    }
                    ui.label(strong("Kiro Manager Lite", 22.0).color(pal.primary));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t_fmt("app.aboutVersion", &[("version", app_ver)]))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                    ui.add_space(22.0);
                    ui.horizontal(|ui| {
                        let btn_group_w = 326.0;
                        let avail = ui.available_width();
                        ui.add_space(((avail - btn_group_w) * 0.5).max(0.0));
                        ui.spacing_mut().item_spacing.x = 12.0;
                        let chk_lbl = if self.checking {
                            t("app.aboutChecking")
                        } else {
                            t("app.aboutCheckUpdate")
                        };
                        let chk_resp = ant_button(
                            ui,
                            pal,
                            &chk_lbl,
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Refresh),
                        );
                        if !self.checking && chk_resp.clicked() {
                            self.start_check(true);
                        }
                        if ant_button(
                            ui,
                            pal,
                            &t("app.aboutJoinGroup"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Users),
                        )
                        .clicked()
                        {
                            self.group_open = true;
                        }
                        if ant_button(
                            ui,
                            pal,
                            "GitHub",
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::ExternalLink),
                        )
                        .clicked()
                        {
                            let _ = open::that_detached(REPO_URL);
                        }
                    });
                });
            });

        ui.add_space(16.0);

        // 内联更新进度卡（存在更新或正在下载时显示）
        if self.check_result.as_ref().is_some_and(|r| r.has_update)
            || self.progress.phase != "idle"
        {
            self.show_inline_update_card(ui, shared);
            ui.add_space(16.0);
        }

        // 2. 版本信息卡片（2 列描述表 + 本机路径）
        section_card(ui, pal, |ui| {
            ui.label(strong(t("app.aboutVersionInfo"), 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);

            desc_row(
                ui,
                pal,
                (&t("app.aboutAppVersion"), app_ver),
                (&t("app.aboutPlatform"), std::env::consts::OS),
            );
            ui.add_space(8.0);
            desc_row(
                ui,
                pal,
                (&tr("app.aboutArch", "架构"), std::env::consts::ARCH),
                ("GUI", "egui 0.38 / eframe"),
            );
            ui.add_space(8.0);
            desc_row(
                ui,
                pal,
                ("Backend", "Pure Rust · Tokio · Axum"),
                (&t("app.aboutTechStack"), "Rust · Tokio · egui · eframe · Axum"),
            );

            ui.add_space(12.0);
            ui.painter().line_segment(
                [
                    pos2(ui.available_rect_before_wrap().min.x, ui.available_rect_before_wrap().min.y),
                    pos2(ui.available_rect_before_wrap().max.x, ui.available_rect_before_wrap().min.y),
                ],
                Stroke::new(1.0, pal.border_secondary),
            );
            ui.add_space(10.0);

            path_row(ui, pal, &tr("app.aboutConfigFile", "主配置文件"), &get_store_path(), true);
            path_row(ui, pal, &t("settings.dataDir"), &get_data_dir(), false);
            path_row(ui, pal, &t("settings.backupDir"), &get_backup_dir(), false);
            path_row(ui, pal, &tr("app.aboutLogDir", "日志目录"), &get_log_dir(), false);
        });

        ui.add_space(16.0);

        // 3. 关于本应用卡片
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                draw_icon(ui, Icon::Info, 15.0, pal.primary);
                ui.label(strong(t("app.aboutIntroTitle"), 15.0).color(pal.text_primary));
            });
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);
            ui.label(RichText::new(t("app.aboutSummary")).size(13.0).color(pal.text_primary));
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr(
                    "app.aboutIntroTextRust",
                    "本应用为原生 Rust 桌面端实现，支持 Windows、macOS 和 Linux 平台。",
                ))
                .size(13.0)
                .color(pal.text_primary),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(t("app.aboutDataPrivacy"))
                    .size(13.0)
                    .color(pal.text_primary),
            );
        });

        ui.add_space(16.0);

        // 4. 主要功能卡片（单列清单，与 AboutView.tsx 一致）
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                draw_icon(ui, Icon::Zap, 15.0, pal.primary);
                ui.label(strong(t("app.aboutFeatures"), 15.0).color(pal.text_primary));
            });
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);

            let colon = t("app.colon");
            for (name_key, desc_key) in FEATURE_KEYS {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    draw_icon(ui, Icon::Check, 12.0, pal.primary);
                    ui.add_space(6.0);
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        &t(name_key),
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::new(
                                13.0,
                                egui::FontFamily::Name("bold".into()),
                            ),
                            color: pal.primary,
                            ..Default::default()
                        },
                    );
                    job.append(
                        &colon,
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(13.0),
                            color: pal.text_muted,
                            ..Default::default()
                        },
                    );
                    job.append(
                        &t(desc_key),
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(13.0),
                            color: pal.text_muted,
                            ..Default::default()
                        },
                    );
                    ui.add(egui::Label::new(job).wrap());
                });
                ui.add_space(6.0);
            }
        });

        ui.add_space(16.0);

        // 5. 作者卡片
        section_card(ui, pal, |ui| {
            ui.label(strong(t("app.aboutAuthor"), 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                // 56px 圆形头像徽章
                let (av_rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                if ui.is_rect_visible(av_rect) {
                    ui.painter()
                        .circle_filled(av_rect.center(), 28.0, pal.primary_bg);
                    ui.painter().circle_stroke(
                        av_rect.center(),
                        28.0,
                        Stroke::new(1.0, pal.primary_border),
                    );
                    let galley = ui.painter().layout_no_wrap(
                        "L".to_string(),
                        egui::FontId::new(22.0, egui::FontFamily::Name("bold".into())),
                        pal.primary,
                    );
                    ui.painter().galley(
                        pos2(
                            av_rect.center().x - galley.size().x * 0.5,
                            av_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        pal.primary,
                    );
                }

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(strong("lucks-cloud", 16.0).color(pal.text_primary));
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(AUTHOR_URL)
                                    .monospace()
                                    .size(12.0)
                                    .color(pal.primary),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        let _ = open::that_detached(AUTHOR_URL);
                    }
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ant_button(
                        ui,
                        pal,
                        &t("app.aboutGithubHome"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        Some(Icon::ExternalLink),
                    )
                    .clicked()
                    {
                        let _ = open::that_detached(AUTHOR_URL);
                    }
                });
            });
        });

        ui.add_space(16.0);

        // 6. 赞助支持卡片
        section_card(ui, pal, |ui| {
            ui.label(strong(t("app.aboutSponsor"), 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new("♥")
                        .size(14.0)
                        .color(Color32::from_rgb(0xeb, 0x2f, 0x96)),
                );
                ui.label(
                    RichText::new(t("app.aboutSponsorText"))
                        .size(13.0)
                        .color(pal.text_muted),
                );
            });
            ui.add_space(12.0);
            Frame::new()
                .fill(pal.bg_block)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tr(
                                "app.aboutSponsorStar",
                                "如果这个项目对你有帮助，欢迎前往 GitHub 点亮 Star 或参与共建",
                            ))
                            .size(13.0)
                            .color(pal.text_secondary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                "GitHub",
                                BtnKind::Default,
                                BtnSize::Small,
                                Some(Icon::ExternalLink),
                            )
                            .clicked()
                            {
                                let _ = open::that_detached(REPO_URL);
                            }
                        });
                    });
                });
        });

        ui.add_space(16.0);

        // 7. 致谢与许可卡片
        section_card(ui, pal, |ui| {
            ui.label(strong(t("app.aboutCredits"), 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);
            ui.label(
                RichText::new(t("app.aboutCreditsText"))
                    .size(13.0)
                    .color(pal.text_muted),
            );
            ui.add_space(10.0);

            let colon = t("app.colon");
            for (name, url, desc_key) in CREDITS {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                    draw_icon(ui, Icon::ExternalLink, 12.0, pal.primary);
                    ui.add_space(4.0);
                    if ui
                        .add(
                            egui::Button::new(strong(name, 13.0).color(pal.primary))
                                .frame(false),
                        )
                        .on_hover_text(url)
                        .clicked()
                    {
                        let _ = open::that_detached(url);
                    }
                    ui.label(RichText::new(&colon).size(13.0).color(pal.text_muted));
                    ui.label(RichText::new(t(desc_key)).size(13.0).color(pal.text_muted));
                });
                ui.add_space(4.0);
            }
        });

        self.show_check_modal(ui.ctx(), shared);
        self.show_group_modal(ui.ctx(), pal);
    }

    fn show_inline_update_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let phase = self.progress.phase.as_str();
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("应用内更新", 15.0).color(pal.text_primary));
                if let Some(ref res) = self.check_result {
                    if res.has_update {
                        let _ = ant_tag(ui, pal, &format!("发现 v{}", res.latest), TagColor::Purple);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ant_button(
                        ui,
                        pal,
                        "打开更新详情窗",
                        BtnKind::Default,
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        shared.push(UiAction::OpenUpdateModal);
                    }
                });
            });
            draw_card_head_divider(ui, pal);
            ui.add_space(10.0);

            match phase {
                "downloading" | "verifying" => {
                    let frac = if self.progress.total > 0 {
                        (self.progress.received as f32 / self.progress.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let status_txt = if phase == "verifying" {
                        "正在校验 SHA-256…".to_string()
                    } else {
                        format!(
                            "正在下载 v{}：{} / {} ({}/s)",
                            self.progress.version,
                            format_bytes(self.progress.received),
                            if self.progress.total > 0 {
                                format_bytes(self.progress.total)
                            } else {
                                "未知".to_string()
                            },
                            format_bytes(self.progress.speed as u64)
                        )
                    };
                    ui.label(status_txt);
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                    ui.add_space(8.0);
                    if ant_button(ui, pal, "取消下载", BtnKind::Danger, BtnSize::Small, None)
                        .clicked()
                    {
                        let tx = self.tx.clone();
                        spawn(async move {
                            let res = cancel_update().await;
                            let _ = tx.send(AboutMsg::Canceled(res));
                            repaint();
                        });
                    }
                }
                "ready" => {
                    ui.label(
                        RichText::new(format!(
                            "v{} 安装包已下载并校验通过（{}）",
                            self.progress.version, self.progress.file_name
                        ))
                        .color(pal.success),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ant_button(
                            ui,
                            pal,
                            "安装并重启",
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            let tx = self.tx.clone();
                            spawn(async move {
                                if let Err(e) = install_update().await {
                                    let _ = tx.send(AboutMsg::InstallError(e));
                                    repaint();
                                }
                            });
                        }
                        if ant_button(
                            ui,
                            pal,
                            "取消更新",
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = cancel_update().await;
                                let _ = tx.send(AboutMsg::Canceled(res));
                                repaint();
                            });
                        }
                    });
                }
                "error" => {
                    if let Some(ref err) = self.progress.error {
                        ui.label(RichText::new(format!("更新失败：{err}")).color(pal.danger));
                    }
                    if let Some(ref res) = self.check_result {
                        if res.has_update {
                            ui.add_space(6.0);
                            if ant_button(
                                ui,
                                pal,
                                "重试下载",
                                BtnKind::Primary,
                                BtnSize::Small,
                                None,
                            )
                            .clicked()
                            {
                                let ver = res.latest.clone();
                                let tx = self.tx.clone();
                                spawn(async move {
                                    let r = download_update(&ver).await;
                                    let _ = tx.send(AboutMsg::DownloadFinished(r));
                                    repaint();
                                });
                            }
                        }
                    }
                }
                _ => {
                    if let Some(ref res) = self.check_result {
                        if res.has_update {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                ui.label(format!("当前 v{} → 最新 v{}", res.current, res.latest));
                                if ant_button(
                                    ui,
                                    pal,
                                    "开始更新",
                                    BtnKind::Primary,
                                    BtnSize::Small,
                                    None,
                                )
                                .clicked()
                                {
                                    let ver = res.latest.clone();
                                    let tx = self.tx.clone();
                                    spawn(async move {
                                        let r = download_update(&ver).await;
                                        let _ = tx.send(AboutMsg::DownloadFinished(r));
                                        repaint();
                                    });
                                }
                            });
                        }
                    }
                }
            }
        });
    }

    fn show_check_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let mut open = self.check_open;
        let mut retry = false;
        let mut close_req = false;

        modal_window(
            ctx,
            "about_check_update",
            &t("app.aboutCheckUpdate"),
            420.0,
            &mut open,
            |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if self.checking {
                        ui.spinner();
                        ui.add_space(10.0);
                        ui.label(strong(t("app.aboutChecking"), 16.0).color(pal.text_primary));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t("app.aboutCheckingDetail"))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    } else if let Some(ref err) = self.check_error {
                        draw_icon(ui, Icon::AlertTriangle, 36.0, pal.danger);
                        ui.add_space(10.0);
                        ui.label(strong(t("app.aboutCheckFailed"), 16.0).color(pal.text_primary));
                        ui.add_space(6.0);
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t("app.aboutCheckFailedDetail"))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    } else {
                        let cur = self
                            .check_result
                            .as_ref()
                            .map(|r| r.current.as_str())
                            .unwrap_or(env!("CARGO_PKG_VERSION"));
                        draw_icon(ui, Icon::Check, 36.0, pal.success);
                        ui.add_space(10.0);
                        ui.label(strong(t("app.aboutUpToDate"), 16.0).color(pal.text_primary));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t_fmt("app.aboutCurrentVersion", &[("version", cur)]))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    ui.add_space(14.0);
                });

                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if self.checking {
                            ui.label(
                                RichText::new(t("app.aboutCheckingFooter"))
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                        } else if self.check_error.is_some() {
                            if ant_button(
                                ui,
                                pal,
                                &t("app.aboutManualUpdate"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::ExternalLink),
                            )
                            .clicked()
                            {
                                close_req = true;
                                let _ = open::that_detached(REPO_URL);
                            }
                            if ant_button(
                                ui,
                                pal,
                                &t("app.aboutRecheck"),
                                BtnKind::Default,
                                BtnSize::Middle,
                                Some(Icon::Refresh),
                            )
                            .clicked()
                            {
                                retry = true;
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
                        } else if ant_button(
                            ui,
                            pal,
                            &t("app.aboutGotIt"),
                            BtnKind::Primary,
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
        self.check_open = open && !close_req;
        if retry {
            self.start_check(true);
        }
    }

    fn show_group_modal(&mut self, ctx: &egui::Context, pal: &ThemePalette) {
        let mut open = self.group_open;
        let mut close_req = false;
        modal_window(
            ctx,
            "about_user_group",
            &t("app.aboutGroupTitle"),
            440.0,
            &mut open,
            |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(18))
                        .show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                draw_icon(ui, Icon::Users, 32.0, pal.primary);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(tr(
                                        "app.aboutGroupFallback",
                                        "欢迎前往 GitHub Discussions / Issues 交流反馈",
                                    ))
                                    .size(13.5)
                                    .color(pal.text_primary),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!("https://github.com/{UPDATE_REPO}/issues"))
                                        .monospace()
                                        .size(12.0)
                                        .color(pal.text_muted),
                                );
                            });
                        });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ant_button(
                                ui,
                                pal,
                                "GitHub",
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::ExternalLink),
                            )
                            .clicked()
                            {
                                close_req = true;
                                let _ = open::that_detached(REPO_URL);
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
                    });
                });
            },
        );
        self.group_open = open && !close_req;
    }
}

fn draw_card_head_divider(ui: &mut egui::Ui, p: &ThemePalette) {
    ui.add_space(10.0);
    let rect = ui.available_rect_before_wrap();
    let y = rect.min.y;
    ui.painter().line_segment(
        [pos2(rect.min.x - 16.0, y), pos2(rect.max.x + 16.0, y)],
        Stroke::new(1.0, p.border_secondary),
    );
}

fn desc_row(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    left: (&str, &str),
    right: (&str, &str),
) {
    ui.columns(2, |cols| {
        for (idx, (k, v)) in [left, right].iter().enumerate() {
            cols[idx].horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.label(
                    RichText::new(format!("{k}{}", t("app.colon")))
                        .size(13.5)
                        .color(pal.text_muted),
                );
                ui.label(RichText::new(*v).size(13.5).color(pal.text_primary));
            });
        }
    });
}

fn path_row(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    path: &Path,
    reveal_file: bool,
) {
    let text = path.to_string_lossy().into_owned();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.allocate_ui_with_layout(
            Vec2::new(88.0, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(label).size(13.0).color(pal.text_muted));
            },
        );
        let btns_reserve = 170.0;
        let path_w = (ui.available_width() - btns_reserve).max(120.0);
        ui.allocate_ui_with_layout(
            Vec2::new(path_w, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(&text)
                            .monospace()
                            .size(12.0)
                            .color(pal.text_primary),
                    )
                    .truncate(),
                )
                .on_hover_text(&text);
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ant_button(
                ui,
                pal,
                &t("app.aboutCopy"),
                BtnKind::Default,
                BtnSize::Small,
                Some(Icon::Copy),
            )
            .clicked()
            {
                match copy_to_clipboard(&text) {
                    Ok(()) => toast("success", t("common.copied")),
                    Err(e) => toast("error", e),
                }
            }
            if ant_button(
                ui,
                pal,
                &if reveal_file {
                    tr("app.revealFile", "定位文件")
                } else {
                    t("common.open")
                },
                BtnKind::Default,
                BtnSize::Small,
                Some(Icon::Folder),
            )
            .clicked()
            {
                if reveal_file && path.exists() {
                    reveal_exported(path);
                } else {
                    let dir = if reveal_file {
                        path.parent().unwrap_or(path)
                    } else {
                        path
                    };
                    let _ = std::fs::create_dir_all(dir);
                    if let Err(e) = open::that_detached(dir) {
                        toast("error", format!("打开失败：{e}"));
                    }
                }
            }
        });
    });
    ui.add_space(4.0);
}
