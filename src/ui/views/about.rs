// 关于视图：品牌横幅、版本信息、关于本应用、主要功能、作者、赞助支持、致谢与许可、检查更新弹窗
use crate::events::{repaint, toast, AppEvent};
use crate::export::reveal_exported;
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
const APP_TAGLINE: &str = "Kiro 多账号 / APIKey管理 · 快捷登录 Kiro IDE / CLI / Crew · 本地反代与客户端接入 · 本地网关与调用统计 · 自动刷新密钥/积分 · 常用工具 · 内置隐私浏览器 · 托盘常驻";

const FEATURES: [(&str, &str); 18] = [
    ("多账号管理", "Google / GitHub / Builder ID / Enterprise SSO 在线登录、OIDC 凭证、读取本机登录态五种添加方式；搜索、多维筛选（含总积分与剩余积分）、排序与批量操作，上千账号依然流畅"),
    ("API Key 管理", "管理 ksk_ 开头的 Kiro API Key，按区域同步额度、测活、查看积分历史；也可用账号凭证直接申请 API Key，支持批量生成"),
    ("分组与展示", "账号与 API Key 共用一套自定义分组，卡片、卡片紧凑、列表三种形态可切换并记住选择"),
    ("快捷登录", "一键把账号写入 Kiro IDE（落盘前实测 profileArn，可自动重启 IDE），也可一键登录 Kiro CLI 与 Kiro Crew，登录前先检测本机安装情况"),
    ("刷新与续期", "密钥与积分各自定时自动刷新，IDE 当前账号的 Token 即将过期前主动续期写盘，避免被登出"),
    ("流式测活", "真实对话测活，模型可搜索、二级可选推理档位，可查看发给官方的每次请求与原始返回"),
    ("订阅与官网", "查看订阅状态与可开通档位、打开 Stripe 账单页、批量生成订阅链接；内置私密浏览器免登录进 Kiro 官网后台"),
    ("本地反代", "账号池或 API Key 池转成 OpenAI / Anthropic / Gemini 兼容接口，轮询选号、失败重试换号、托管联网搜索，带请求日志与按 Key 用量统计"),
    ("客户端接入", "Claude Code、Codex、Cursor、VS Code 等 12 个命令行与桌面客户端一键写入配置，写入前完整备份、可一键还原"),
    ("本地网关", "把 Kiro IDE 的 AI 请求接管到指定 API Key，运行中可随时换 Key，按真实请求统计请求数、成功率与积分，调用历史可回看"),
    ("用量与历史", "记录每次刷新的积分变化，趋势曲线、明细表与 Excel 导出"),
    ("导入导出", "卡密、JSON、CSV、TXT 互通，可批量导入多个文件、分割导出为压缩包"),
    ("常用工具", "自动同意 AI 操作、网关错误自动续接、机器码重置与恢复、Kiro UA 请求头版本号（按官方真实组合切换 Kiro IDE / AWS SDK 版本）、出站域名统计、出口 IP 与网站连通性检测"),
    ("隐私打码", "一键遮住邮箱、昵称、API Key、备注与分组标签，账号与 API Key 可分别勾选打码内容，截图录屏更安心"),
    ("系统日志", "主进程与界面日志同一时间线，按级别、分类、关键字与时间筛选并可导出"),
    ("个性化设置", "主题风格与主题色、左右 / 上下布局、控件尺寸、HTTP 代理、内置浏览器地区、定时备份与初始化"),
    ("应用内更新", "发现新版本后直接在应用里下载、校验 SHA-256 并安装，显示下载进度，可随时取消"),
    ("桌面端体验", "系统托盘常驻（查看当前账号、刷新、切号）、关闭行为可配、自定义协议唤起、单实例锁"),
];

const CREDITS: [(&str, &str, &str); 6] = [
    ("Kiro-account-manager", "https://github.com/chaogei/Kiro-account-manager", "Kiro 多账号管理器，本项目账户管理接口实现的来源（AGPL-3.0）"),
    ("Kiro-Go", "https://github.com/Quorinex/Kiro-Go", "把 Kiro 账号转换为 OpenAI / Anthropic 兼容 API 的 Go 服务"),
    ("kiro.rs", "https://github.com/hank9999/kiro.rs", "Rust 编写的 Anthropic Claude API 兼容代理，将请求转换为 Kiro API"),
    ("new-api", "https://github.com/QuantumNous/new-api", "连接模型、应用与 Agent 的 AI 网关"),
    ("sub2api", "https://github.com/touwaeriol/sub2api", "AI API 网关平台，订阅配额分发管理"),
    ("Kiro", "https://github.com/kirodotdev/Kiro", "Kiro 官方仓库"),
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
                        RichText::new(format!("版本 {app_ver}"))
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
                            "检查更新中…"
                        } else {
                            "检查更新"
                        };
                        let chk_resp = ant_button(
                            ui,
                            pal,
                            chk_lbl,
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
                            "加入交流群",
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
            ui.label(strong("版本信息", 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);

            desc_row(
                ui,
                pal,
                ("应用版本", app_ver),
                ("平台", std::env::consts::OS),
            );
            ui.add_space(8.0);
            desc_row(
                ui,
                pal,
                ("架构", std::env::consts::ARCH),
                ("GUI 框架", "egui 0.38 / eframe"),
            );
            ui.add_space(8.0);
            desc_row(
                ui,
                pal,
                ("后端", "Pure Rust · Tokio · Axum"),
                ("技术栈", "Rust · Tokio · egui · eframe · Axum"),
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

            path_row(ui, pal, "主配置文件", &get_store_path(), true);
            path_row(ui, pal, "数据目录", &get_data_dir(), false);
            path_row(ui, pal, "备份目录", &get_backup_dir(), false);
            path_row(ui, pal, "日志目录", &get_log_dir(), false);
        });

        ui.add_space(16.0);

        // 3. 关于本应用卡片
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                draw_icon(ui, Icon::Info, 15.0, pal.primary);
                ui.label(strong("关于本应用", 15.0).color(pal.text_primary));
            });
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);
            ui.label(RichText::new(APP_TAGLINE).size(13.0).color(pal.text_primary));
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "本应用为原生 Rust 桌面端实现，支持 Windows、macOS 和 Linux 平台。所有账号数据均加密保存在本机，不会上传到任何服务器。",
                )
                .size(13.0)
                .color(pal.text_primary),
            );
        });

        ui.add_space(16.0);

        // 4. 主要功能卡片（单列清单，与 AboutView.vue 一致）
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                draw_icon(ui, Icon::Zap, 15.0, pal.primary);
                ui.label(strong("主要功能", 15.0).color(pal.text_primary));
            });
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);

            for (name, desc) in FEATURES {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    draw_icon(ui, Icon::Check, 12.0, pal.primary);
                    ui.add_space(6.0);
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        name,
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
                        "：",
                        0.0,
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(13.0),
                            color: pal.text_muted,
                            ..Default::default()
                        },
                    );
                    job.append(
                        desc,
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
            ui.label(strong("作者", 15.0).color(pal.text_primary));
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
                        "GitHub 主页",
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
            ui.label(strong("赞助支持", 15.0).color(pal.text_primary));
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
                    RichText::new("本项目免费开源，如果它帮你省了力气，可以请作者喝杯咖啡，完全自愿。")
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
                            RichText::new("如果这个项目对你有帮助，欢迎前往 GitHub 点亮 Star 或参与共建")
                                .size(13.0)
                                .color(pal.text_secondary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                "前往 GitHub",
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
            ui.label(strong("致谢与许可", 15.0).color(pal.text_primary));
            draw_card_head_divider(ui, pal);
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "本项目以 AGPL-3.0 许可开源。感谢以下开源项目的先行探索，本项目在它们的基础上学习、借鉴与重新实现：",
                )
                .size(13.0)
                .color(pal.text_muted),
            );
            ui.add_space(10.0);

            for (name, url, desc) in CREDITS {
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
                    ui.label(RichText::new("：").size(13.0).color(pal.text_muted));
                    ui.label(RichText::new(desc).size(13.0).color(pal.text_muted));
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
            "检查更新",
            420.0,
            &mut open,
            |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    if self.checking {
                        ui.spinner();
                        ui.add_space(10.0);
                        ui.label(strong("正在检查更新", 16.0).color(pal.text_primary));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("正在连接 GitHub 并获取最新版本，请稍候…")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    } else if let Some(ref err) = self.check_error {
                        draw_icon(ui, Icon::AlertTriangle, 36.0, pal.danger);
                        ui.add_space(10.0);
                        ui.label(strong("检查更新失败", 16.0).color(pal.text_primary));
                        ui.add_space(6.0);
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("可以稍后重试，或前往项目主页手动下载最新版本。")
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
                        ui.label(strong("已是最新版本", 16.0).color(pal.text_primary));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!("当前版本 v{cur}"))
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
                                RichText::new("正在检查，请勿关闭…")
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                        } else if self.check_error.is_some() {
                            if ant_button(
                                ui,
                                pal,
                                "手动更新",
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
                                "重新检查",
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
                                "关闭",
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
                            "好的",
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
            "用户交流群",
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
                                    RichText::new("欢迎前往 GitHub Discussions / Issues 交流反馈")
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
                                "打开 GitHub",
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
                                "关闭",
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
                    RichText::new(format!("{k}："))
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
                "复制",
                BtnKind::Default,
                BtnSize::Small,
                Some(Icon::Copy),
            )
            .clicked()
            {
                match copy_to_clipboard(&text) {
                    Ok(()) => toast("success", "路径已复制"),
                    Err(e) => toast("error", e),
                }
            }
            if ant_button(
                ui,
                pal,
                if reveal_file { "定位文件" } else { "打开目录" },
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
