use crate::events::{repaint, toast, AppEvent};
use crate::export::reveal_exported;
use crate::logging::get_log_dir;
use crate::runtime::spawn;
use crate::store::{get_backup_dir, get_data_dir, get_store_path};
use crate::types::{UpdateCheckResult, UpdateProgress};
use crate::ui::helpers::{copy_to_clipboard, format_bytes};
use crate::ui::icons::Icon;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::widgets::{
    badge_pill, card_shadow, modal_window, primary_btn, section_card, section_header,
};
use crate::updater::installer::{
    cancel_update, download_update, get_update_progress, install_update,
};
use crate::updater::{check_for_update, UPDATE_REPO};
use egui::{Color32, RichText, Vec2};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

static APP_LOGO_PNG: &[u8] = include_bytes!("../../../resources/tray/app.png");

const REPO_URL: &str = "https://github.com/lucks-cloud/kiro-manager-lite";
const AUTHOR_URL: &str = "https://github.com/lucks-cloud";
const APP_TAGLINE: &str = "Kiro 多账号 / APIKey管理 · 快捷登录 Kiro IDE / CLI / Crew · 本地反代与客户端接入 · 本地网关与调用统计 · 自动刷新密钥/积分 · 常用工具 · 内置隐私浏览器 · 托盘常驻";

const FEATURES: [(&str, &str); 18] = [
    ("多账号管理", "Google / GitHub / Builder ID / Enterprise SSO 在线登录、OIDC 凭证、读取本机登录态五种添加方式；搜索、多维筛选、排序与批量操作"),
    ("API Key 管理", "管理 ksk_ 开头的 Kiro API Key，按区域同步额度、测活、查看积分历史；也可用账号凭证直接申请 API Key，支持批量生成"),
    ("分组与展示", "账号与 API Key 共用一套自定义分组，卡片、卡片紧凑、列表三种形态可切换并记住选择"),
    ("快捷登录", "一键把账号写入 Kiro IDE（落盘前实测 profileArn，可自动重启 IDE），也可一键登录 Kiro CLI 与 Kiro Crew"),
    ("刷新与续期", "密钥与积分各自定时自动刷新，IDE 当前账号的 Token 即将过期前主动续期写盘，避免被登出"),
    ("流式测活", "真实对话测活，模型可搜索、二级可选推理档位，可查看发给官方的每次请求与原始返回"),
    ("订阅与官网", "查看订阅状态与可开通档位、打开 Stripe 账单页、批量生成订阅链接；内置私密浏览器免登录进 Kiro 官网后台"),
    ("本地反代", "账号池或 API Key 池转成 OpenAI / Anthropic / Gemini 兼容接口，轮询选号、失败重试换号、托管联网搜索"),
    ("客户端接入", "Claude Code、Codex、Cursor、VS Code 等 12 个命令行与桌面客户端一键写入配置，写入前完整备份、可一键还原"),
    ("本地网关", "把 Kiro IDE 的 AI 请求接管到指定 API Key，运行中可随时换 Key，按真实请求统计请求数、成功率与积分"),
    ("用量与历史", "记录每次刷新的积分变化，趋势曲线、明细表与 Excel 导出"),
    ("导入导出", "卡密、JSON、CSV、TXT 互通，可批量导入多个文件、分割导出为压缩包"),
    ("常用工具", "自动同意 AI 操作、网关错误自动续接、机器码重置与恢复、Kiro UA 请求头版本号、出站域名统计、网络检测"),
    ("隐私打码", "一键遮住邮箱、昵称、API Key、备注与分组标签，账号与 API Key 可分别勾选打码内容"),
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

        // Hero Banner
        egui::Frame::new()
            .fill(pal.bg_card)
            .stroke(egui::Stroke::new(1.0, pal.primary_border))
            .corner_radius(egui::CornerRadius::same(14))
            .shadow(card_shadow(pal))
            .inner_margin(egui::Margin::same(22))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(4.0);
                    if let Some(ref tex) = self.logo_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(68.0))
                                .corner_radius(egui::CornerRadius::same(16)),
                        );
                        ui.add_space(10.0);
                    }
                    ui.label(
                        RichText::new("Kiro Manager Lite")
                            .size(23.0)
                            .strong()
                            .color(pal.primary),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        let avail = ui.available_width();
                        ui.add_space(((avail - 165.0) * 0.5).max(0.0));
                        badge_pill(ui, &format!("v{app_ver}"), pal.primary);
                        badge_pill(ui, "Pure Rust · Zero WebView", pal.success);
                    });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let avail = ui.available_width();
                        ui.add_space(((avail - 310.0) * 0.5).max(0.0));
                        if ui
                            .add_enabled(
                                !self.checking,
                                primary_btn(
                                    if self.checking {
                                        "检查更新中…"
                                    } else {
                                        "检查更新"
                                    },
                                    pal,
                                ),
                            )
                            .clicked()
                        {
                            self.start_check(true);
                        }
                        if ui.button("GitHub 仓库").clicked() {
                            let _ = open::that_detached(REPO_URL);
                        }
                        let releases_url = format!("https://github.com/{UPDATE_REPO}/releases");
                        if ui.button("Releases 发布页").clicked() {
                            let _ = open::that_detached(releases_url);
                        }
                    });
                    ui.add_space(4.0);
                });
            });

        ui.add_space(12.0);

        // Update Progress / Status Card (inline)
        if self.check_result.as_ref().is_some_and(|r| r.has_update)
            || self.progress.phase != "idle"
        {
            self.show_inline_update_card(ui, shared);
            ui.add_space(12.0);
        }

        // Version & Paths Card
        section_card(ui, pal, |ui| {
            section_header(
                ui,
                pal,
                Icon::Info,
                pal.info,
                "版本与存储路径",
                "本地配置、备份与日志文件位置",
            );
            ui.add_space(10.0);

            info_row(ui, "应用版本", &format!("v{app_ver}"));
            info_row(
                ui,
                "运行平台",
                &format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
            );
            info_row(ui, "技术栈", "Pure Rust · Tokio · egui 0.38 · eframe");

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            path_row(ui, "主配置文件", &get_store_path(), true);
            path_row(ui, "数据目录", &get_data_dir(), false);
            path_row(ui, "备份目录", &get_backup_dir(), false);
            path_row(ui, "日志目录", &get_log_dir(), false);
        });

        ui.add_space(12.0);

        // About Application
        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::FileText, pal.primary, "关于本应用", "");
            ui.add_space(8.0);
            ui.label(RichText::new(APP_TAGLINE).color(pal.text_primary));
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "本应用为原生 Rust 桌面端实现，支持 Windows、macOS 和 Linux 平台。所有账号数据均加密保存在本机，不会上传到任何服务器。",
                )
                .color(pal.text_muted),
            );
        });

        ui.add_space(12.0);

        // Main Features (2-column grid of sleek sub-cards)
        section_card(ui, pal, |ui| {
            section_header(
                ui,
                pal,
                Icon::Zap,
                pal.primary,
                "核心特性与功能模块",
                "18 项原生加速模块 · 全流程覆盖账号 / 网关 / 本地反代",
            );
            ui.add_space(10.0);
            for pair in FEATURES.chunks(2) {
                ui.columns(2, |cols| {
                    for (ci, (name, desc)) in pair.iter().enumerate() {
                        egui::Frame::new()
                            .fill(pal.bg_block)
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(12, 10))
                            .show(&mut cols[ci], |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new(*name).strong().color(pal.primary));
                                ui.add_space(2.0);
                                ui.label(RichText::new(*desc).small().color(pal.text_secondary));
                            });
                    }
                });
                ui.add_space(6.0);
            }
        });

        ui.add_space(12.0);

        // Author & Credits
        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Shield, pal.success, "致谢与开源许可", "AGPL-3.0 开源协议");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("作者：").strong());
                ui.label("lucks-cloud");
                if ui.small_button("GitHub 主页").clicked() {
                    let _ = open::that_detached(AUTHOR_URL);
                }
            });
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "感谢以下开源项目的先行探索，本项目在它们的基础上学习、借鉴与重新实现：",
                )
                .color(pal.text_muted),
            );
            ui.add_space(6.0);
            for (name, url, desc) in CREDITS {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(name).strong().color(pal.primary),
                            )
                            .frame(false),
                        )
                        .on_hover_text(url)
                        .clicked()
                    {
                        let _ = open::that_detached(url);
                    }
                    ui.label(RichText::new(format!("· {desc}")).color(pal.text_muted));
                });
            }
        });

        self.show_check_modal(ui.ctx(), shared);
    }

    fn show_inline_update_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let phase = self.progress.phase.as_str();
        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("应用内更新").size(15.0).strong());
                if let Some(ref res) = self.check_result {
                    if res.has_update {
                        badge_pill(ui, &format!("发现 v{}", res.latest), pal.primary);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("打开更新详情窗").clicked() {
                        shared.push(UiAction::OpenUpdateModal);
                    }
                });
            });
            ui.add_space(6.0);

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
                    ui.add_space(6.0);
                    if ui
                        .add(
                            egui::Button::new(RichText::new("取消下载").color(pal.danger)),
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
                }
                "ready" => {
                    ui.label(
                        RichText::new(format!(
                            "v{} 安装包已下载并校验通过（{}）",
                            self.progress.version, self.progress.file_name
                        ))
                        .color(pal.success),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("安装并重启").color(Color32::WHITE),
                                )
                                .fill(pal.primary),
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
                        if ui.button("取消更新").clicked() {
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
                            ui.add_space(4.0);
                            if ui.button("重试下载").clicked() {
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
                                ui.label(format!(
                                    "当前 v{} → 最新 v{}",
                                    res.current, res.latest
                                ));
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("开始更新").color(Color32::WHITE),
                                        )
                                        .fill(pal.primary),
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
                    ui.add_space(6.0);
                    if self.checking {
                        ui.spinner();
                        ui.add_space(6.0);
                        ui.label(RichText::new("正在检查更新").size(15.0).strong());
                        ui.label(
                            RichText::new("正在连接 GitHub 并获取最新版本，请稍候…")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    } else if let Some(ref err) = self.check_error {
                        ui.label(
                            RichText::new("✕ 检查更新失败")
                                .size(15.0)
                                .strong()
                                .color(pal.danger),
                        );
                        ui.add_space(4.0);
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                        ui.label(
                            RichText::new("可以稍后重试，或前往项目主页手动下载最新版本。")
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    } else {
                        let cur = self
                            .check_result
                            .as_ref()
                            .map(|r| r.current.as_str())
                            .unwrap_or(env!("CARGO_PKG_VERSION"));
                        ui.label(
                            RichText::new("✓ 已是最新版本")
                                .size(15.0)
                                .strong()
                                .color(pal.success),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("当前版本 v{cur}"))
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                    }
                    ui.add_space(10.0);
                });

                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.checking {
                            ui.label(
                                RichText::new("正在检查，请勿关闭…")
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                        } else if self.check_error.is_some() {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("手动更新").color(Color32::WHITE),
                                    )
                                    .fill(pal.primary),
                                )
                                .clicked()
                            {
                                close_req = true;
                                let _ = open::that_detached(format!(
                                    "https://github.com/{UPDATE_REPO}/releases"
                                ));
                            }
                            if ui.button("重新检查").clicked() {
                                retry = true;
                            }
                            if ui.button("关闭").clicked() {
                                close_req = true;
                            }
                        } else if ui
                            .add(
                                egui::Button::new(RichText::new("好的").color(Color32::WHITE))
                                    .fill(pal.primary),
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
}

fn info_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.add_sized([100.0, 20.0], egui::Label::new(RichText::new(label).size(13.0)));
        ui.label(RichText::new(value).size(13.0));
    });
}

fn path_row(ui: &mut egui::Ui, label: &str, path: &Path, reveal_file: bool) {
    let text = path.to_string_lossy().into_owned();
    ui.horizontal_wrapped(|ui| {
        ui.add_sized([100.0, 22.0], egui::Label::new(RichText::new(label).size(13.0)));
        ui.label(RichText::new(&text).monospace().size(12.0));
        if ui
            .small_button(if reveal_file { "定位文件" } else { "打开目录" })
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
        if ui.small_button("复制").clicked() {
            match copy_to_clipboard(&text) {
                Ok(()) => toast("success", "路径已复制"),
                Err(e) => toast("error", e),
            }
        }
    });
    ui.add_space(2.0);
}
