use crate::accounts::scheduler::scheduler_snapshot as account_scheduler_snapshot;
use crate::backup::scheduler::{backup_status, run_backup_now};
use crate::backup::{
    apply_backup, build_backup, parse_backup, summarize_backup, wipe_local_data, DataFile,
};
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_file;
use crate::gateway::scheduler::scheduler_snapshot as key_scheduler_snapshot;
use crate::gateway::{disable_gateway, load_keys};
use crate::kiro::cli_env::{kiro_cli_env_written, remove_kiro_cli_env};
use crate::kiro::machine_id::restore_machine_id;
use crate::kiro::permissions::{disable_shell_auto_approve, get_shell_auto_approve_status};
use crate::proxy::clients::{restore_proxy_client, ClientApplyInfo};
use crate::runtime::{spawn, spawn_blocking};
use crate::store::{
    get_backup_dir, get_data_dir, get_machine_id_backup, get_settings,
    proxy_client_backup_targets, set_settings,
};
use crate::types::{
    normalize_backup_cycle, normalize_backup_keep, normalize_portal_locale,
    normalize_retry_statuses, AppSettings, BackupCycle, BackupScheduleStatus, DataBackupSummary,
    BACKUP_KEEP_MAX, BACKUP_KEEP_MIN, BACKUP_MIN_INTERVAL_MINUTES, DEFAULT_PORTAL_LOCALE,
    DEFAULT_REGION,
};
use crate::ui::helpers::{
    copy_to_clipboard, format_checked_at, format_full_datetime, pick_open_file,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::parse_hex_color;
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::views::tools::{RECOMMENDED_RETRY_STATUSES, RETRYABLE_STATUS_OPTIONS};
use crate::ui::widgets::{
    chip_toggle, danger_btn, modal_window, section_card, section_header,
};
use crate::utils::now_ms;
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use serde_json::{json, Map, Value};
use std::sync::mpsc::{self, Receiver, Sender};

const COLOR_PRESETS: [(&str, &str); 7] = [
    ("#7c3aed", "紫罗兰"),
    ("#1677ff", "天空蓝"),
    ("#13c2c2", "青碧色"),
    ("#52c41a", "翡翠绿"),
    ("#fa8c16", "琥珀橙"),
    ("#eb2f96", "樱花粉"),
    ("#f5222d", "朱砂红"),
];

const ACCOUNT_PRIVACY_OPTIONS: [(&str, &str); 4] = [
    ("email", "邮箱"),
    ("nickname", "昵称"),
    ("note", "备注"),
    ("group", "分组标签"),
];
const KEY_PRIVACY_OPTIONS: [(&str, &str); 4] = [
    ("apiKey", "API Key"),
    ("email", "邮箱"),
    ("note", "备注"),
    ("group", "分组标签"),
];

const BACKUP_CYCLE_OPTIONS: [(&str, &str); 7] = [
    ("day", "每天"),
    ("nDays", "N天"),
    ("hour", "每小时"),
    ("nHours", "N小时"),
    ("nMinutes", "N分钟"),
    ("week", "每周"),
    ("month", "每月"),
];

const WEEKDAY_LABELS: [&str; 7] = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];

const PORTAL_LOCALE_PRESETS: [(&str, &str); 50] = [
    ("zh-CN", "中国大陆（zh-CN）"),
    ("zh-HK", "中国香港特别行政区（zh-HK）"),
    ("zh-TW", "中国台湾地区（zh-TW）"),
    ("zh-MO", "中国澳门特别行政区（zh-MO）"),
    ("zh-SG", "新加坡（zh-SG）"),
    ("en-US", "美国（en-US）"),
    ("en-GB", "英国（en-GB）"),
    ("en-AU", "澳大利亚（en-AU）"),
    ("en-CA", "加拿大（en-CA）"),
    ("en-NZ", "新西兰（en-NZ）"),
    ("en-IN", "印度（en-IN）"),
    ("en-IE", "爱尔兰（en-IE）"),
    ("de-DE", "德国（de-DE）"),
    ("de-CH", "瑞士（de-CH）"),
    ("fr-FR", "法国（fr-FR）"),
    ("fr-CA", "加拿大（法语）（fr-CA）"),
    ("it-IT", "意大利（it-IT）"),
    ("es-ES", "西班牙（es-ES）"),
    ("es-MX", "墨西哥（es-MX）"),
    ("ru-RU", "俄罗斯（ru-RU）"),
    ("ja-JP", "日本（ja-JP）"),
    ("ko-KR", "韩国（ko-KR）"),
    ("pt-BR", "巴西（pt-BR）"),
    ("pt-PT", "葡萄牙（pt-PT）"),
    ("nl-NL", "荷兰（nl-NL）"),
    ("sv-SE", "瑞典（sv-SE）"),
    ("nb-NO", "挪威（nb-NO）"),
    ("da-DK", "丹麦（da-DK）"),
    ("fi-FI", "芬兰（fi-FI）"),
    ("pl-PL", "波兰（pl-PL）"),
    ("cs-CZ", "捷克（cs-CZ）"),
    ("hu-HU", "匈牙利（hu-HU）"),
    ("ro-RO", "罗马尼亚（ro-RO）"),
    ("el-GR", "希腊（el-GR）"),
    ("tr-TR", "土耳其（tr-TR）"),
    ("vi-VN", "越南（vi-VN）"),
    ("th-TH", "泰国（th-TH）"),
    ("id-ID", "印度尼西亚（id-ID）"),
    ("ms-MY", "马来西亚（ms-MY）"),
    ("ar-SA", "沙特阿拉伯（ar-SA）"),
    ("ar-AE", "阿联酋（ar-AE）"),
    ("bg-BG", "保加利亚（bg-BG）"),
    ("hr-HR", "克罗地亚（hr-HR）"),
    ("sk-SK", "斯洛伐克（sk-SK）"),
    ("lt-LT", "立陶宛（lt-LT）"),
    ("lv-LV", "拉脱维亚（lv-LV）"),
    ("et-EE", "爱沙尼亚（et-EE）"),
    ("fil-PH", "菲律宾（fil-PH）"),
    ("uk-UA", "乌克兰（uk-UA）"),
    ("af-ZA", "南非（af-ZA）"),
];

const ENTERPRISE_REGIONS: [&str; 6] = [
    "us-east-1",
    "us-west-2",
    "eu-central-1",
    "eu-west-1",
    "ap-northeast-1",
    "ap-southeast-1",
];

enum SettingsMsg {
    BackupStatus(BackupScheduleStatus),
    BackupRan(BackupScheduleStatus),
    ExportDone(Result<bool, String>),
    ImportPicked(Result<Option<(DataFile, DataBackupSummary)>, String>),
    ImportApplied(Result<(), String>),
    ResetDone,
}

pub struct SettingsViewState {
    initialized: bool,
    tx: Sender<SettingsMsg>,
    rx: Receiver<SettingsMsg>,

    custom_color_draft: String,
    last_primary_color: String,

    enterprise_url_draft: String,
    enterprise_region_draft: String,
    last_enterprise_url: String,
    last_enterprise_region: String,

    proxy_draft: String,
    last_proxy_url: String,

    locale_custom_mode: bool,
    locale_draft: String,
    last_locale: String,

    gateway_attempts_draft: u32,
    gateway_delay_draft: u64,
    last_gateway_attempts: u32,
    last_gateway_delay: u64,

    backup_state: Option<BackupScheduleStatus>,
    backing_up: bool,
    exporting: bool,
    importing: bool,
    resetting: bool,

    import_preview: Option<(DataFile, DataBackupSummary)>,
    reset_confirm_open: bool,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let s = get_settings();
        let locale = if s.portal_locale.is_empty() {
            DEFAULT_PORTAL_LOCALE.to_string()
        } else {
            s.portal_locale.clone()
        };
        let is_preset = PORTAL_LOCALE_PRESETS.iter().any(|(v, _)| *v == locale);
        Self {
            initialized: false,
            tx,
            rx,
            custom_color_draft: s.primary_color.clone(),
            last_primary_color: s.primary_color.clone(),
            enterprise_url_draft: s.enterprise_start_url.clone(),
            enterprise_region_draft: s.enterprise_region.clone(),
            last_enterprise_url: s.enterprise_start_url.clone(),
            last_enterprise_region: s.enterprise_region.clone(),
            proxy_draft: s.proxy_url.clone(),
            last_proxy_url: s.proxy_url.clone(),
            locale_custom_mode: !is_preset,
            locale_draft: locale.clone(),
            last_locale: locale,
            gateway_attempts_draft: s.gateway_retry_max_attempts,
            gateway_delay_draft: s.gateway_retry_delay_ms,
            last_gateway_attempts: s.gateway_retry_max_attempts,
            last_gateway_delay: s.gateway_retry_delay_ms,
            backup_state: None,
            backing_up: false,
            exporting: false,
            importing: false,
            resetting: false,
            import_preview: None,
            reset_confirm_open: false,
        }
    }
}

impl SettingsViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        if let AppEvent::BackupStatusChanged(st) = event {
            self.backup_state = Some(st.clone());
        }
    }

    fn ensure_init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.fetch_backup_status();
    }

    fn fetch_backup_status(&self) {
        let tx = self.tx.clone();
        spawn(async move {
            let st = backup_status().await;
            let _ = tx.send(SettingsMsg::BackupStatus(st));
            repaint();
        });
    }

    fn drain_messages(&mut self, shared: &mut UiShared<'_>) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                SettingsMsg::BackupStatus(st) => {
                    self.backup_state = Some(st);
                }
                SettingsMsg::BackupRan(st) => {
                    self.backing_up = false;
                    if let Some(ref err) = st.last_error {
                        toast("error", format!("备份失败：{err}"));
                    } else {
                        toast("success", "已备份到备份目录");
                    }
                    self.backup_state = Some(st);
                }
                SettingsMsg::ExportDone(res) => {
                    self.exporting = false;
                    match res {
                        Ok(true) => toast("success", "已导出数据"),
                        Ok(false) => {}
                        Err(e) => toast("error", format!("导出失败：{e}")),
                    }
                }
                SettingsMsg::ImportPicked(res) => {
                    self.importing = false;
                    match res {
                        Ok(Some(pair)) => {
                            self.import_preview = Some(pair);
                        }
                        Ok(None) => {}
                        Err(e) => toast("error", format!("读取备份失败：{e}")),
                    }
                }
                SettingsMsg::ImportApplied(res) => {
                    self.importing = false;
                    match res {
                        Ok(()) => {
                            self.import_preview = None;
                            toast("success", "数据导入完成，正在重启应用…");
                            relaunch_app();
                        }
                        Err(e) => toast("error", format!("导入失败：{e}")),
                    }
                }
                SettingsMsg::ResetDone => {
                    self.resetting = false;
                    self.reset_confirm_open = false;
                    shared.push(UiAction::ApplyThemeSettings);
                    toast("success", "已初始化全部数据，正在重启应用…");
                    relaunch_app();
                }
            }
        }
    }

    fn save_patch(&self, patch: Value, shared: &mut UiShared<'_>) -> AppSettings {
        let updated = set_settings(patch);
        shared.push(UiAction::ApplyThemeSettings);
        updated
    }

    fn sync_drafts(&mut self, s: &AppSettings) {
        if s.primary_color != self.last_primary_color {
            self.last_primary_color = s.primary_color.clone();
            self.custom_color_draft = s.primary_color.clone();
        }
        if s.enterprise_start_url != self.last_enterprise_url {
            self.last_enterprise_url = s.enterprise_start_url.clone();
            self.enterprise_url_draft = s.enterprise_start_url.clone();
        }
        if s.enterprise_region != self.last_enterprise_region {
            self.last_enterprise_region = s.enterprise_region.clone();
            self.enterprise_region_draft = s.enterprise_region.clone();
        }
        if s.proxy_url != self.last_proxy_url {
            self.last_proxy_url = s.proxy_url.clone();
            self.proxy_draft = s.proxy_url.clone();
        }
        if s.portal_locale != self.last_locale {
            self.last_locale = s.portal_locale.clone();
            self.locale_draft = s.portal_locale.clone();
            if !PORTAL_LOCALE_PRESETS.iter().any(|(v, _)| *v == s.portal_locale) {
                self.locale_custom_mode = true;
            }
        }
        if s.gateway_retry_max_attempts != self.last_gateway_attempts {
            self.last_gateway_attempts = s.gateway_retry_max_attempts;
            self.gateway_attempts_draft = s.gateway_retry_max_attempts;
        }
        if s.gateway_retry_delay_ms != self.last_gateway_delay {
            self.last_gateway_delay = s.gateway_retry_delay_ms;
            self.gateway_delay_draft = s.gateway_retry_delay_ms;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        self.ensure_init();
        self.drain_messages(shared);

        let s = get_settings();
        self.sync_drafts(&s);

        self.show_appearance_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_account_refresh_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_apikey_refresh_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_network_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_portal_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_import_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_tray_card(ui, &s, shared);
        ui.add_space(12.0);
        self.show_data_card(ui, shared);
        ui.add_space(12.0);
        self.show_backup_card(ui, &s, shared);

        self.show_modals(ui.ctx(), shared);
    }

    fn show_appearance_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        section_card(ui, pal, |ui| {
            section_header(
                ui,
                pal,
                Icon::Sliders,
                pal.primary,
                "外观与隐私",
                "自定义明暗主题、主色调、导航布局与隐私遮罩",
            );
            ui.add_space(10.0);

            // Theme Mode
            setting_row(ui, "主题风格", |ui| {
                for (val, lbl) in [("auto", "自动"), ("light", "浅色"), ("dark", "深色")] {
                    if chip_toggle(ui, pal, lbl, s.theme_mode == val).clicked() {
                        self.save_patch(json!({ "themeMode": val }), shared);
                    }
                }
                ui.label(
                    RichText::new("「自动」跟随系统浅色 / 深色切换")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Primary Color Swatches + Custom Hex
            setting_row(ui, "主题色", |ui| {
                for (hex, label) in COLOR_PRESETS {
                    let c = parse_hex_color(hex, pal.primary);
                    let selected = s.primary_color.eq_ignore_ascii_case(hex);
                    let (swatch_r, resp) =
                        ui.allocate_exact_size(Vec2::splat(26.0), egui::Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if ui.is_rect_visible(swatch_r) {
                        let center = swatch_r.center();
                        if selected {
                            ui.painter().circle_stroke(center, 12.5, Stroke::new(2.0, c));
                            ui.painter().circle_filled(center, 9.5, c);
                            paint_icon(
                                ui.painter(),
                                egui::Rect::from_center_size(center, Vec2::splat(11.0)),
                                Icon::Check,
                                Color32::WHITE,
                            );
                        } else {
                            let r = if resp.hovered() { 10.5 } else { 9.5 };
                            ui.painter().circle_filled(center, r, c);
                        }
                    }
                    if resp.on_hover_text(label).clicked() {
                        self.custom_color_draft = hex.to_string();
                        self.save_patch(json!({ "primaryColor": hex }), shared);
                    }
                }
            });
            setting_row(ui, "自定义颜色", |ui| {
                let preview = parse_hex_color(&self.custom_color_draft, pal.primary);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(20.0, 20.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(4), preview);
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_color_draft)
                        .hint_text("#7c3aed")
                        .desired_width(96.0),
                );
                let valid = is_valid_hex(&self.custom_color_draft);
                if ui
                    .add_enabled(valid, egui::Button::new("应用颜色"))
                    .clicked()
                {
                    let hex = self.custom_color_draft.trim().to_ascii_lowercase();
                    self.save_patch(json!({ "primaryColor": hex }), shared);
                    toast("success", "主题色已更新");
                }
                if !valid && !self.custom_color_draft.trim().is_empty() {
                    ui.label(RichText::new("请输入 #RRGGBB").size(11.5).color(pal.danger));
                }
            });

            // Layout Mode
            setting_row(ui, "布局风格", |ui| {
                for (val, lbl) in [("side", "左右布局"), ("top", "上下布局")] {
                    if chip_toggle(ui, pal, lbl, s.layout_mode == val).clicked() {
                        self.save_patch(json!({ "layoutMode": val }), shared);
                    }
                }
                ui.label(
                    RichText::new("左右布局把导航放在左侧，上下布局把导航放到顶部")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Component Size
            setting_row(ui, "控件尺寸", |ui| {
                for (val, lbl) in [("small", "紧凑"), ("middle", "适中"), ("large", "大尺寸")] {
                    if chip_toggle(ui, pal, lbl, s.component_size == val).clicked() {
                        self.save_patch(json!({ "componentSize": val }), shared);
                    }
                }
            });

            // Privacy Mode & Privacy Fields
            setting_row(ui, "隐私打码", |ui| {
                let mut pm = s.privacy_mode;
                if ui.checkbox(&mut pm, "启用隐私打码").changed() {
                    self.save_patch(json!({ "privacyMode": pm }), shared);
                }
                ui.label(
                    RichText::new("列表与详情中隐藏邮箱、昵称、API Key 等隐私信息")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "账号打码字段", |ui| {
                for (field, label) in ACCOUNT_PRIVACY_OPTIONS {
                    let locked = field == "email";
                    let mut checked = locked || s.account_privacy_fields.iter().any(|f| f == field);
                    if ui
                        .add_enabled(!locked, egui::Checkbox::new(&mut checked, label))
                        .changed()
                    {
                        let mut next: Vec<String> = vec!["email".to_string()];
                        for (opt_f, _) in ACCOUNT_PRIVACY_OPTIONS {
                            if opt_f == "email" {
                                continue;
                            }
                            let keep = if opt_f == field {
                                checked
                            } else {
                                s.account_privacy_fields.iter().any(|f| f == opt_f)
                            };
                            if keep {
                                next.push(opt_f.to_string());
                            }
                        }
                        self.save_patch(json!({ "accountPrivacyFields": next }), shared);
                    }
                }
            });

            setting_row(ui, "Key 打码字段", |ui| {
                for (field, label) in KEY_PRIVACY_OPTIONS {
                    let locked = field == "apiKey";
                    let mut checked = locked || s.key_privacy_fields.iter().any(|f| f == field);
                    if ui
                        .add_enabled(!locked, egui::Checkbox::new(&mut checked, label))
                        .changed()
                    {
                        let mut next: Vec<String> = vec!["apiKey".to_string()];
                        for (opt_f, _) in KEY_PRIVACY_OPTIONS {
                            if opt_f == "apiKey" {
                                continue;
                            }
                            let keep = if opt_f == field {
                                checked
                            } else {
                                s.key_privacy_fields.iter().any(|f| f == opt_f)
                            };
                            if keep {
                                next.push(opt_f.to_string());
                            }
                        }
                        self.save_patch(json!({ "keyPrivacyFields": next }), shared);
                    }
                }
            });

            // Usage Precision & Login Private Mode
            setting_row(ui, "积分两位小数", |ui| {
                let mut up = s.usage_precision;
                if ui.checkbox(&mut up, "显示两位小数").changed() {
                    self.save_patch(json!({ "usagePrecision": up }), shared);
                }
            });

            setting_row(ui, "无痕登录", |ui| {
                let mut lp = s.login_private_mode;
                if ui.checkbox(&mut lp, "在线登录默认打开无痕/隐私浏览器窗口").changed() {
                    self.save_patch(json!({ "loginPrivateMode": lp }), shared);
                }
            });

            // Enterprise SSO Defaults
            setting_row(ui, "Enterprise URL", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.enterprise_url_draft)
                        .hint_text("https://your-org.awsapps.com/start")
                        .desired_width(280.0),
                );
                if ui.button("保存").clicked() {
                    let url = self.enterprise_url_draft.trim().to_string();
                    self.last_enterprise_url = url.clone();
                    self.save_patch(json!({ "enterpriseStartUrl": url }), shared);
                    toast("success", "Enterprise Start URL 已保存");
                }
            });

            setting_row(ui, "Enterprise 区域", |ui| {
                egui::ComboBox::from_id_salt("settings_enterprise_region")
                    .selected_text(&self.enterprise_region_draft)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for reg in ENTERPRISE_REGIONS {
                            if ui
                                .selectable_label(self.enterprise_region_draft == reg, reg)
                                .clicked()
                            {
                                self.enterprise_region_draft = reg.to_string();
                                self.last_enterprise_region = reg.to_string();
                                self.save_patch(json!({ "enterpriseRegion": reg }), shared);
                            }
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut self.enterprise_region_draft)
                        .hint_text(DEFAULT_REGION)
                        .desired_width(130.0),
                );
                if ui.button("保存").clicked() {
                    let reg = if self.enterprise_region_draft.trim().is_empty() {
                        DEFAULT_REGION.to_string()
                    } else {
                        self.enterprise_region_draft.trim().to_string()
                    };
                    self.enterprise_region_draft = reg.clone();
                    self.last_enterprise_region = reg.clone();
                    self.save_patch(json!({ "enterpriseRegion": reg }), shared);
                    toast("success", "Enterprise 区域已保存");
                }
            });
        });
    }

    fn show_account_refresh_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        let sched = account_scheduler_snapshot();

        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                section_header(ui, pal, Icon::Refresh, pal.info, "账号刷新", "");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("任务管理").clicked() {
                        shared.push(UiAction::OpenRefreshLogs {
                            scope: "account".to_string(),
                        });
                    }
                });
            });
            ui.add_space(6.0);

            setting_row(ui, "自动刷新密钥", |ui| {
                let mut v = s.auto_refresh;
                if ui.checkbox(&mut v, "开启").changed() {
                    self.save_patch(json!({ "autoRefresh": v }), shared);
                }
                ui.label(
                    RichText::new("只刷新 30 分钟内即将过期的账号，避免无谓轮换 Refresh Token")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "IDE 主动续期", |ui| {
                let mut v = s.proactive_renewal_enabled;
                if ui.checkbox(&mut v, "开启").changed() {
                    self.save_patch(json!({ "proactiveRenewalEnabled": v }), shared);
                }
                ui.label(
                    RichText::new(
                        "在 IDE 激活账号的 token 剩 ~15 分钟时抢先 refresh，让 Kiro IDE 永远不自己 refresh",
                    )
                    .size(12.0)
                    .color(pal.text_muted),
                );
            });

            setting_row(ui, "自动刷新用量", |ui| {
                let mut v = s.auto_refresh_usage;
                if ui.checkbox(&mut v, "开启").changed() {
                    self.save_patch(json!({ "autoRefreshUsage": v }), shared);
                }
                ui.label(
                    RichText::new("定期拉取账号的积分用量与订阅信息")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "密钥刷新间隔", |ui| {
                let mut v = s.key_refresh_interval.clamp(1, 600);
                ui.add_enabled_ui(s.auto_refresh, |ui| {
                    let r = ui.add(egui::DragValue::new(&mut v).range(1..=600).speed(1.0));
                    if r.changed() || r.lost_focus() {
                        let clamped = v.clamp(1, 600);
                        if clamped != s.key_refresh_interval {
                            self.save_patch(json!({ "keyRefreshInterval": clamped }), shared);
                        }
                    }
                    ui.label("分钟");
                });
                ui.label(
                    RichText::new(next_refresh_text(sched.next_key_refresh_at))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "用量刷新间隔", |ui| {
                let mut v = s.usage_refresh_interval.clamp(1, 600);
                ui.add_enabled_ui(s.auto_refresh_usage, |ui| {
                    let r = ui.add(egui::DragValue::new(&mut v).range(1..=600).speed(1.0));
                    if r.changed() || r.lost_focus() {
                        let clamped = v.clamp(1, 600);
                        if clamped != s.usage_refresh_interval {
                            self.save_patch(json!({ "usageRefreshInterval": clamped }), shared);
                        }
                    }
                    ui.label("分钟");
                });
                ui.label(
                    RichText::new(next_refresh_text(sched.next_usage_refresh_at))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "批量并发", |ui| {
                let mut v = s.concurrency.clamp(1, 20);
                let r = ui.add(egui::DragValue::new(&mut v).range(1..=20).speed(0.2));
                if r.changed() || r.lost_focus() {
                    let clamped = v.clamp(1, 20);
                    if clamped != s.concurrency {
                        self.save_patch(json!({ "concurrency": clamped }), shared);
                    }
                }
                ui.label(
                    RichText::new("并发过高容易被限流")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "频率限制", |ui| {
                ui.label("每刷新");
                let mut every = s.refresh_throttle_every.clamp(1, 10_000);
                let r1 = ui.add(
                    egui::DragValue::new(&mut every)
                        .range(1..=10_000)
                        .speed(1.0),
                );
                if r1.changed() || r1.lost_focus() {
                    let clamped = every.clamp(1, 10_000);
                    if clamped != s.refresh_throttle_every {
                        self.save_patch(json!({ "refreshThrottleEvery": clamped }), shared);
                    }
                }
                ui.label("个，等待");
                let mut wait = s.refresh_throttle_wait_seconds.clamp(0, 3_600);
                let r2 = ui.add(egui::DragValue::new(&mut wait).range(0..=3_600).speed(1.0));
                if r2.changed() || r2.lost_focus() {
                    let clamped = wait.clamp(0, 3_600);
                    if clamped != s.refresh_throttle_wait_seconds {
                        self.save_patch(
                            json!({ "refreshThrottleWaitSeconds": clamped }),
                            shared,
                        );
                    }
                }
                ui.label("秒再继续");
                ui.label(
                    RichText::new("（等待填 0 表示不限制）")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "删除前确认", |ui| {
                let mut v = s.confirm_before_delete;
                if ui.checkbox(&mut v, "删除账号前弹出确认框").changed() {
                    self.save_patch(json!({ "confirmBeforeDelete": v }), shared);
                }
            });

            tips_box(
                ui,
                pal,
                &[
                    "自动刷新密钥只处理 30 分钟内即将过期的账号，自动刷新用量覆盖全部非封禁、凭证未失效的账号。",
                    "密钥刷新与用量刷新各走一条通道、各自计时；同一个账号不会同时被两边刷新。",
                    "主动续期只对 IDE 当前激活的账号维护定时器，续期成功后写回磁盘并刷新界面。",
                ],
            );
        });
    }

    fn show_apikey_refresh_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        let sched = key_scheduler_snapshot();
        let selected_statuses = normalize_retry_statuses(&s.gateway_retry_statuses);

        section_card(ui, pal, |ui| {
            ui.horizontal(|ui| {
                section_header(ui, pal, Icon::Key, pal.primary, "API Key 刷新与网关重试", "");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("任务管理").clicked() {
                        shared.push(UiAction::OpenRefreshLogs {
                            scope: "apikey".to_string(),
                        });
                    }
                });
            });
            ui.add_space(6.0);

            setting_row(ui, "自动刷新用量", |ui| {
                let mut v = s.auto_refresh_api_key_usage;
                if ui.checkbox(&mut v, "开启").changed() {
                    self.save_patch(json!({ "autoRefreshApiKeyUsage": v }), shared);
                }
                ui.label(
                    RichText::new("定期同步全部 API Key 的订阅类型与积分用量")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "用量刷新间隔", |ui| {
                let mut v = s.api_key_usage_refresh_interval.clamp(1, 600);
                ui.add_enabled_ui(s.auto_refresh_api_key_usage, |ui| {
                    let r = ui.add(egui::DragValue::new(&mut v).range(1..=600).speed(1.0));
                    if r.changed() || r.lost_focus() {
                        let clamped = v.clamp(1, 600);
                        if clamped != s.api_key_usage_refresh_interval {
                            self.save_patch(
                                json!({ "apiKeyUsageRefreshInterval": clamped }),
                                shared,
                            );
                        }
                    }
                    ui.label("分钟");
                });
                ui.label(
                    RichText::new(next_refresh_text(sched.next_usage_refresh_at))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "批量并发", |ui| {
                let mut v = s.api_key_refresh_concurrency.clamp(1, 20);
                let r = ui.add(egui::DragValue::new(&mut v).range(1..=20).speed(0.2));
                if r.changed() || r.lost_focus() {
                    let clamped = v.clamp(1, 20);
                    if clamped != s.api_key_refresh_concurrency {
                        self.save_patch(
                            json!({ "apiKeyRefreshConcurrency": clamped }),
                            shared,
                        );
                    }
                }
                ui.label(
                    RichText::new("每批同时同步的 API Key 数量")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "频率限制", |ui| {
                ui.label("每刷新");
                let mut every = s.api_key_throttle_every.clamp(1, 10_000);
                let r1 = ui.add(
                    egui::DragValue::new(&mut every)
                        .range(1..=10_000)
                        .speed(1.0),
                );
                if r1.changed() || r1.lost_focus() {
                    let clamped = every.clamp(1, 10_000);
                    if clamped != s.api_key_throttle_every {
                        self.save_patch(json!({ "apiKeyThrottleEvery": clamped }), shared);
                    }
                }
                ui.label("个，等待");
                let mut wait = s.api_key_throttle_wait_seconds.clamp(0, 3_600);
                let r2 = ui.add(egui::DragValue::new(&mut wait).range(0..=3_600).speed(1.0));
                if r2.changed() || r2.lost_focus() {
                    let clamped = wait.clamp(0, 3_600);
                    if clamped != s.api_key_throttle_wait_seconds {
                        self.save_patch(
                            json!({ "apiKeyThrottleWaitSeconds": clamped }),
                            shared,
                        );
                    }
                }
                ui.label("秒再继续");
                ui.label(
                    RichText::new("（等待填 0 表示不限制）")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "删除前确认", |ui| {
                let mut v = s.confirm_before_delete_api_key;
                if ui.checkbox(&mut v, "删除 API Key 前弹出二次确认").changed() {
                    self.save_patch(json!({ "confirmBeforeDeleteApiKey": v }), shared);
                }
            });

            ui.separator();
            ui.add_space(4.0);
            setting_row(ui, "网关自动重试", |ui| {
                let mut v = s.gateway_auto_retry_throttle;
                if ui
                    .checkbox(&mut v, "API Key 网关遇限流/瞬时错误自动等待重发")
                    .changed()
                {
                    let mut patch = Map::new();
                    patch.insert("gatewayAutoRetryThrottle".into(), Value::Bool(v));
                    if v && selected_statuses.is_empty() {
                        patch.insert(
                            "gatewayRetryStatuses".into(),
                            json!(RECOMMENDED_RETRY_STATUSES),
                        );
                    }
                    self.save_patch(Value::Object(patch), shared);
                }
            });

            ui.add_enabled_ui(s.gateway_auto_retry_throttle, |ui| {
                setting_row(ui, "重试策略", |ui| {
                    ui.label("最多重试");
                    let r1 = ui.add(
                        egui::DragValue::new(&mut self.gateway_attempts_draft)
                            .range(1..=100)
                            .speed(0.2),
                    );
                    if r1.changed() || r1.lost_focus() {
                        let c = self.gateway_attempts_draft.clamp(1, 100);
                        self.gateway_attempts_draft = c;
                        if c != s.gateway_retry_max_attempts {
                            self.last_gateway_attempts = c;
                            self.save_patch(json!({ "gatewayRetryMaxAttempts": c }), shared);
                        }
                    }
                    ui.label("次   间隔");
                    let r2 = ui.add(
                        egui::DragValue::new(&mut self.gateway_delay_draft)
                            .range(0..=60_000)
                            .speed(10.0),
                    );
                    if r2.changed() || r2.lost_focus() {
                        let c = self.gateway_delay_draft.clamp(0, 60_000);
                        self.gateway_delay_draft = c;
                        if c != s.gateway_retry_delay_ms {
                            self.last_gateway_delay = c;
                            self.save_patch(json!({ "gatewayRetryDelayMs": c }), shared);
                        }
                    }
                    ui.label("ms");
                    if ui.button("恢复推荐").clicked() {
                        self.save_patch(
                            json!({ "gatewayRetryStatuses": RECOMMENDED_RETRY_STATUSES }),
                            shared,
                        );
                        toast("success", "已恢复推荐状态码");
                    }
                });

                setting_row(ui, "触发状态码", |ui| {
                    for opt in RETRYABLE_STATUS_OPTIONS {
                        let on = selected_statuses.contains(&opt.status);
                        let lbl = if opt.recommended {
                            format!("{} {} ★", opt.status, opt.label)
                        } else {
                            format!("{} {}", opt.status, opt.label)
                        };
                        if chip_toggle(ui, pal, &lbl, on)
                            .on_hover_text(opt.desc)
                            .clicked()
                        {
                            let mut next = selected_statuses.clone();
                            if on {
                                next.retain(|&x| x != opt.status);
                            } else {
                                next.push(opt.status);
                            }
                            let norm = normalize_retry_statuses(&next);
                            self.save_patch(json!({ "gatewayRetryStatuses": norm }), shared);
                        }
                    }
                });
            });
        });
    }

    fn show_network_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Globe, pal.info, "网络配置", "");
            ui.add_space(8.0);

            setting_row(ui, "用量接口", |ui| {
                for (val, lbl) in [
                    ("rest", "REST（q.*.amazonaws.com，推荐）"),
                    ("cbor", "CBOR（app.kiro.dev 门户）"),
                ] {
                    if ui.radio(s.usage_api_type == val, lbl).clicked() {
                        self.save_patch(json!({ "usageApiType": val }), shared);
                    }
                }
            });

            setting_row(ui, "启用代理", |ui| {
                let mut v = s.proxy_enabled;
                if ui.checkbox(&mut v, "使用自定义 HTTP/HTTPS/SOCKS 代理").changed() {
                    self.save_patch(json!({ "proxyEnabled": v }), shared);
                }
            });

            setting_row(ui, "代理地址", |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.proxy_draft)
                        .hint_text("http://127.0.0.1:7890")
                        .desired_width(280.0),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("保存").clicked() || enter {
                    let trimmed = self.proxy_draft.trim().to_string();
                    self.last_proxy_url = trimmed.clone();
                    self.save_patch(json!({ "proxyUrl": trimmed }), shared);
                    toast("success", "代理地址已保存");
                }
                ui.label(
                    RichText::new("留空则回退到系统环境变量 HTTPS_PROXY / HTTP_PROXY")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });
        });
    }

    fn show_portal_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        let current_locale = if s.portal_locale.is_empty() {
            DEFAULT_PORTAL_LOCALE
        } else {
            s.portal_locale.as_str()
        };

        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::ExternalLink, pal.primary, "内置浏览器", "");
            ui.add_space(8.0);

            setting_row(ui, "浏览器地区", |ui| {
                let selected_label = if self.locale_custom_mode {
                    "自定义…".to_string()
                } else {
                    PORTAL_LOCALE_PRESETS
                        .iter()
                        .find(|(v, _)| *v == current_locale)
                        .map(|(_, l)| (*l).to_string())
                        .unwrap_or_else(|| current_locale.to_string())
                };
                egui::ComboBox::from_id_salt("settings_portal_locale")
                    .selected_text(selected_label)
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for (val, label) in PORTAL_LOCALE_PRESETS {
                            if ui
                                .selectable_label(!self.locale_custom_mode && current_locale == val, label)
                                .clicked()
                            {
                                self.locale_custom_mode = false;
                                self.locale_draft = val.to_string();
                                self.last_locale = val.to_string();
                                self.save_patch(json!({ "portalLocale": val }), shared);
                            }
                        }
                        if ui
                            .selectable_label(self.locale_custom_mode, "自定义…")
                            .clicked()
                        {
                            self.locale_custom_mode = true;
                            self.locale_draft = current_locale.to_string();
                        }
                    });
                ui.label(
                    RichText::new("修改后 Accept-Language 立即生效")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            if self.locale_custom_mode {
                setting_row(ui, "自定义标签", |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.locale_draft)
                            .hint_text("例如 zh-Hant-HK")
                            .desired_width(170.0),
                    );
                    let enter =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("保存").clicked() || enter {
                        let norm = normalize_portal_locale(Some(&self.locale_draft));
                        self.locale_draft = norm.clone();
                        if PORTAL_LOCALE_PRESETS.iter().any(|(v, _)| *v == norm) {
                            self.locale_custom_mode = false;
                        }
                        if norm != current_locale {
                            self.last_locale = norm.clone();
                            self.save_patch(json!({ "portalLocale": norm }), shared);
                        }
                        toast("success", "浏览器地区已保存");
                    }
                    ui.label(
                        RichText::new(format!("当前生效：{current_locale}"))
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                });
            }

            tips_box(
                ui,
                pal,
                &[
                    "作用于内置浏览器打开的所有网页（含「前往官网」及其弹出的窗口），决定 Accept-Language 与页面区域，影响显示的语言与价格币种。",
                    "不改变本应用自身的界面语言，也不影响账号所属的 AWS 区域。",
                ],
            );
        });
    }

    fn show_import_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Download, pal.info, "批量导入", "");
            ui.add_space(8.0);
            setting_row(ui, "并发数", |ui| {
                let mut v = s.import_concurrency.clamp(1, 100);
                let r = ui.add(egui::DragValue::new(&mut v).range(1..=100).speed(1.0));
                if r.changed() || r.lost_focus() {
                    let clamped = v.clamp(1, 100);
                    if clamped != s.import_concurrency {
                        self.save_patch(json!({ "importConcurrency": clamped }), shared);
                    }
                }
                ui.label(
                    RichText::new("同时验证的账号数量，建议范围 10-100，过大可能导致 API 限流")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });
        });
    }

    fn show_tray_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Server, pal.primary, "系统托盘与常驻", "");
            ui.add_space(8.0);

            setting_row(ui, "启用系统托盘", |ui| {
                let mut v = s.tray_enabled;
                if ui.checkbox(&mut v, "在系统托盘显示图标").changed() {
                    self.save_patch(json!({ "trayEnabled": v }), shared);
                }
            });

            setting_row(ui, "关闭按钮行为", |ui| {
                ui.add_enabled_ui(s.tray_enabled, |ui| {
                    let label = match s.close_action.as_str() {
                        "ask" => "每次询问",
                        "quit" => "退出程序",
                        _ => "最小化到托盘",
                    };
                    egui::ComboBox::from_id_salt("settings_close_action")
                        .selected_text(label)
                        .width(160.0)
                        .show_ui(ui, |ui| {
                            for (val, lbl) in [
                                ("ask", "每次询问"),
                                ("minimize", "最小化到托盘"),
                                ("quit", "退出程序"),
                            ] {
                                if ui.selectable_label(s.close_action == val, lbl).clicked() {
                                    self.save_patch(json!({ "closeAction": val }), shared);
                                }
                            }
                        });
                });
                ui.label(
                    RichText::new("点击窗口关闭按钮时的行为")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            tips_box(
                ui,
                pal,
                &[
                    "双击托盘图标可以显示主窗口；右键托盘图标可以显示菜单。",
                    "托盘菜单可以查看当前账户信息、刷新和一键切号。",
                ],
            );
        });
    }

    fn show_data_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let data_dir = get_data_dir();
        let data_dir_str = data_dir.to_string_lossy().into_owned();

        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Folder, pal.warning, "数据管理", "");
            ui.add_space(8.0);

            setting_row(ui, "数据目录", |ui| {
                ui.label(RichText::new(&data_dir_str).monospace().size(12.0));
                if ui.small_button("打开目录").clicked() {
                    let _ = std::fs::create_dir_all(&data_dir);
                    if let Err(e) = open::that_detached(&data_dir) {
                        toast("error", format!("打开目录失败：{e}"));
                    }
                }
                if ui.small_button("复制").clicked() {
                    match copy_to_clipboard(&data_dir_str) {
                        Ok(()) => toast("success", "路径已复制"),
                        Err(e) => toast("error", e),
                    }
                }
            });

            setting_row(ui, "导入导出", |ui| {
                if ui
                    .add_enabled(
                        !self.exporting,
                        egui::Button::new(if self.exporting {
                            "导出中…"
                        } else {
                            "导出数据"
                        }),
                    )
                    .clicked()
                {
                    self.exporting = true;
                    let tx = self.tx.clone();
                    spawn(async move {
                        let content = tokio::task::spawn_blocking(build_backup)
                            .await
                            .unwrap_or_default();
                        let filename =
                            format!("kiro-manager-lite-backup-{}.json", export_stamp());
                        let res = export_to_file(&content, &filename).await.map(|v| {
                            v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false)
                        });
                        let _ = tx.send(SettingsMsg::ExportDone(res));
                        repaint();
                    });
                }

                if ui
                    .add_enabled(
                        !self.importing,
                        egui::Button::new(if self.importing {
                            "读取中…"
                        } else {
                            "导入数据"
                        }),
                    )
                    .clicked()
                {
                    self.importing = true;
                    let tx = self.tx.clone();
                    spawn(async move {
                        let picked = spawn_blocking(|| pick_open_file(&["json"]))
                            .await
                            .ok()
                            .flatten();
                        let Some(path) = picked else {
                            let _ = tx.send(SettingsMsg::ImportPicked(Ok(None)));
                            repaint();
                            return;
                        };
                        let res = match tokio::fs::read_to_string(&path).await {
                            Ok(text) => match parse_backup(&text) {
                                Ok(file) => {
                                    let sum = summarize_backup(&file).into_data_backup_summary(
                                        path.to_string_lossy().into_owned(),
                                    );
                                    Ok(Some((file, sum)))
                                }
                                Err(e) => Err(e),
                            },
                            Err(e) => Err(e.to_string()),
                        };
                        let _ = tx.send(SettingsMsg::ImportPicked(res));
                        repaint();
                    });
                }

                let reset_btn = danger_btn(
                    if self.resetting {
                        "初始化中…"
                    } else {
                        "初始化全部数据"
                    },
                    pal,
                );
                if ui.add_enabled(!self.resetting, reset_btn).clicked() {
                    self.reset_confirm_open = true;
                }
            });

            tips_box(
                ui,
                pal,
                &[
                    "导出内容：账号、Kiro API Key、账号与 API Key 的用量记录、本地反代的 API Key。设置项、反代监听配置等不在其中。",
                    "导出为明文 .json 文件，包含账号凭证与各类 API Key，请妥善保管。",
                    "导入只接受本应用导出的 .json 文件，替换本机对应的数据，其余数据保持不变；完成后应用自动重启。",
                    "初始化会先还原本应用改过的外部配置（机器码、Kiro IDE 端点、自动同意 AI 操作、已写入的桌面 agent），再清掉全部数据、日志、历史记录和备份目录。",
                ],
            );
        });
    }

    fn show_backup_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        let cycle = normalize_backup_cycle(&s.backup_cycle);
        let backup_dir = get_backup_dir();
        let backup_dir_str = backup_dir.to_string_lossy().into_owned();

        section_card(ui, pal, |ui| {
            section_header(ui, pal, Icon::Clock, pal.success, "备份计划", "");
            ui.add_space(8.0);

            setting_row(ui, "备份计划", |ui| {
                let mut v = s.backup_enabled;
                if ui.checkbox(&mut v, "开启自动备份").changed() {
                    self.save_patch(json!({ "backupEnabled": v }), shared);
                    self.fetch_backup_status();
                }
                ui.label(
                    RichText::new("开启后按下面的周期静默备份，内容与「导出数据」完全一致")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "执行周期", |ui| {
                ui.add_enabled_ui(s.backup_enabled, |ui| {
                    let cur_label = BACKUP_CYCLE_OPTIONS
                        .iter()
                        .find(|(v, _)| *v == cycle.cycle_type)
                        .map(|(_, l)| *l)
                        .unwrap_or("N分钟");

                    let mut next_cycle = cycle.clone();
                    let mut changed = false;

                    egui::ComboBox::from_id_salt("settings_backup_cycle_type")
                        .selected_text(cur_label)
                        .width(100.0)
                        .show_ui(ui, |ui| {
                            for (val, lbl) in BACKUP_CYCLE_OPTIONS {
                                if ui
                                    .selectable_label(cycle.cycle_type == val, lbl)
                                    .clicked()
                                {
                                    next_cycle.cycle_type = val.to_string();
                                    if val == "nMinutes" {
                                        next_cycle.n = next_cycle.n.max(30);
                                    }
                                    changed = true;
                                }
                            }
                        });

                    let ct = next_cycle.cycle_type.as_str();
                    if matches!(ct, "nDays" | "nHours" | "nMinutes") {
                        let min_n = if ct == "nMinutes" {
                            BACKUP_MIN_INTERVAL_MINUTES
                        } else {
                            1
                        };
                        let max_n = match ct {
                            "nDays" => 365,
                            "nHours" => 720,
                            _ => 10_080,
                        };
                        let unit = match ct {
                            "nDays" => "天",
                            "nHours" => "小时",
                            _ => "分钟",
                        };
                        let r = ui.add(
                            egui::DragValue::new(&mut next_cycle.n)
                                .range(min_n..=max_n)
                                .speed(1.0),
                        );
                        if r.changed() || r.lost_focus() {
                            changed = true;
                        }
                        ui.label(unit);
                    }

                    if ct == "week" {
                        let wd_lbl = WEEKDAY_LABELS
                            .get(next_cycle.weekday as usize)
                            .copied()
                            .unwrap_or("周一");
                        egui::ComboBox::from_id_salt("settings_backup_weekday")
                            .selected_text(wd_lbl)
                            .width(80.0)
                            .show_ui(ui, |ui| {
                                for (idx, lbl) in WEEKDAY_LABELS.iter().enumerate() {
                                    if ui
                                        .selectable_label(next_cycle.weekday == idx as i64, *lbl)
                                        .clicked()
                                    {
                                        next_cycle.weekday = idx as i64;
                                        changed = true;
                                    }
                                }
                            });
                    }

                    if ct == "month" {
                        egui::ComboBox::from_id_salt("settings_backup_month_day")
                            .selected_text(format!("{} 号", next_cycle.day))
                            .width(80.0)
                            .show_ui(ui, |ui| {
                                for d in 1..=31 {
                                    if ui
                                        .selectable_label(next_cycle.day == d, format!("{d} 号"))
                                        .clicked()
                                    {
                                        next_cycle.day = d;
                                        changed = true;
                                    }
                                }
                            });
                    }

                    if matches!(ct, "day" | "nDays" | "week" | "month") {
                        let r = ui.add(
                            egui::DragValue::new(&mut next_cycle.hour)
                                .range(0..=23)
                                .speed(0.2),
                        );
                        if r.changed() || r.lost_focus() {
                            changed = true;
                        }
                        ui.label("时");
                    }

                    if ct != "nMinutes" {
                        let r = ui.add(
                            egui::DragValue::new(&mut next_cycle.minute)
                                .range(0..=59)
                                .speed(0.5),
                        );
                        if r.changed() || r.lost_focus() {
                            changed = true;
                        }
                        ui.label("分");
                    }

                    if changed {
                        let normalized = normalize_backup_cycle(&next_cycle);
                        self.save_patch(json!({ "backupCycle": normalized }), shared);
                        self.fetch_backup_status();
                    }
                });
            });

            let desc = describe_backup_cycle(&cycle);
            let next_text = match (s.backup_enabled, self.backup_state.as_ref().and_then(|b| b.next_at)) {
                (true, Some(ts)) => format!(" · 下次执行 {}", format_checked_at(Some(ts))),
                _ => String::new(),
            };
            setting_row(ui, "", |ui| {
                ui.label(
                    RichText::new(format!("{desc}{next_text}"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "保留份数", |ui| {
                ui.add_enabled_ui(s.backup_enabled, |ui| {
                    ui.label("最新");
                    let mut keep = normalize_backup_keep(s.backup_keep);
                    let r = ui.add(
                        egui::DragValue::new(&mut keep)
                            .range(BACKUP_KEEP_MIN..=BACKUP_KEEP_MAX)
                            .speed(0.5),
                    );
                    if r.changed() || r.lost_focus() {
                        let norm = normalize_backup_keep(keep);
                        if norm != s.backup_keep {
                            self.save_patch(json!({ "backupKeep": norm }), shared);
                        }
                    }
                    ui.label("份");
                });
                ui.label(
                    RichText::new("超出的旧备份在下次备份后自动删除")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, "备份目录", |ui| {
                ui.label(RichText::new(&backup_dir_str).monospace().size(12.0));
                if ui.small_button("打开备份目录").clicked() {
                    let _ = std::fs::create_dir_all(&backup_dir);
                    if let Err(e) = open::that_detached(&backup_dir) {
                        toast("error", format!("打开备份目录失败：{e}"));
                    }
                }
            });

            let last_str = match &self.backup_state {
                Some(st) if st.last_at.is_some() => format!(
                    "上次备份：{} · 现有 {} 份{}",
                    format_checked_at(st.last_at),
                    st.count,
                    st.last_error
                        .as_deref()
                        .map(|e| format!("（失败：{e}）"))
                        .unwrap_or_default()
                ),
                Some(st) => format!("上次备份：还没有备份过 · 现有 {} 份", st.count),
                None => "正在读取备份状态…".to_string(),
            };
            setting_row(ui, "备份状态", |ui| {
                ui.label(RichText::new(last_str).size(12.0).color(pal.text_muted));
            });

            setting_row(ui, "", |ui| {
                if ui
                    .add_enabled(
                        !self.backing_up,
                        egui::Button::new(if self.backing_up {
                            "备份中…"
                        } else {
                            "☁ 立即备份"
                        }),
                    )
                    .clicked()
                {
                    self.backing_up = true;
                    let tx = self.tx.clone();
                    spawn(async move {
                        let st = run_backup_now().await;
                        let _ = tx.send(SettingsMsg::BackupRan(st));
                        repaint();
                    });
                }
            });
        });
    }

    fn show_modals(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;

        // Import preview modal
        if let Some((file, sum)) = self.import_preview.clone() {
            let mut open = true;
            let mut cancel = false;
            let mut do_apply = false;
            modal_window(
                ctx,
                "settings_import_confirm",
                "导入数据确认",
                500.0,
                &mut open,
                |ui| {
                    let mut parts = Vec::new();
                    if let Some(n) = sum.accounts {
                        parts.push(format!("{n} 个账号"));
                    }
                    if let Some(n) = sum.api_keys {
                        parts.push(format!("{n} 个 Kiro API Key"));
                    }
                    if let Some(n) = sum.proxy_keys {
                        parts.push(format!("{n} 个反代 API Key"));
                    }
                    if sum.usage_history {
                        parts.push("用量记录".to_string());
                    }

                    ui.label(format!(
                        "导出时间：{}{}",
                        if sum.exported_at > 0 {
                            format_full_datetime(Some(sum.exported_at))
                        } else {
                            "未知".to_string()
                        },
                        if sum.app_version.is_empty() {
                            String::new()
                        } else {
                            format!("（v{}）", sum.app_version)
                        }
                    ));
                    ui.label(format!(
                        "包含：{}",
                        if parts.is_empty() {
                            "无可导入的内容".to_string()
                        } else {
                            parts.join("、")
                        }
                    ));
                    ui.label(
                        RichText::new(
                            "文件里带了的部分会替换本机对应的数据，没带的部分和设置等其他数据保持不变；完成后应用自动重启。",
                        )
                        .size(12.5)
                        .color(pal.text_muted),
                    );
                    if sum.newer_schema {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "⚠ 该文件来自更新版本的应用，本版本认识的部分会照常导入，其余部分会被忽略。",
                            )
                            .size(12.0)
                            .color(pal.warning),
                        );
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = egui::Button::new(
                                RichText::new("导入并重启").color(Color32::WHITE),
                            )
                            .fill(pal.danger);
                            if ui.add_enabled(!self.importing, btn).clicked() {
                                do_apply = true;
                            }
                            if ui.add_enabled(!self.importing, egui::Button::new("取消")).clicked() {
                                cancel = true;
                            }
                        });
                    });
                },
            );
            if !open || cancel {
                self.import_preview = None;
            } else if do_apply && !self.importing {
                self.importing = true;
                let tx = self.tx.clone();
                spawn(async move {
                    let res = spawn_blocking(move || apply_backup(&file))
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|r| r);
                    let _ = tx.send(SettingsMsg::ImportApplied(res));
                    repaint();
                });
            }
        }

        // Reset all confirmation modal
        let mut open_reset = self.reset_confirm_open;
        let mut reset_go = false;
        modal_window(
            ctx,
            "settings_reset_all_confirm",
            "⚠ 初始化全部数据",
            480.0,
            &mut open_reset,
            |ui| {
                ui.label("删除全部账号、API Key、设置、本地反代配置与反代 API Key、日志、历史记录和备份目录里的所有备份，和初次安装时一样。");
                ui.add_space(6.0);
                ui.label(
                    RichText::new("该操作不可撤销，完成后应用自动重启。")
                        .color(pal.danger)
                        .strong(),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new(if self.resetting {
                                "正在初始化…"
                            } else {
                                "确认初始化"
                            })
                            .color(Color32::WHITE),
                        )
                        .fill(pal.danger);
                        if ui.add_enabled(!self.resetting, btn).clicked() {
                            reset_go = true;
                        }
                        if ui.add_enabled(!self.resetting, egui::Button::new("取消")).clicked() {
                            self.reset_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open_reset {
            self.reset_confirm_open = false;
        }
        if reset_go && !self.resetting {
            self.resetting = true;
            let tx = self.tx.clone();
            spawn(async move {
                // Restore external configurations cleanly before wiping local store
                if get_shell_auto_approve_status().await.has_backup {
                    let _ = disable_shell_auto_approve().await;
                }
                if get_machine_id_backup().is_some() {
                    let _ = restore_machine_id().await;
                }
                if load_keys().enabled {
                    let _ = disable_gateway().await;
                }
                if kiro_cli_env_written() {
                    let _ = remove_kiro_cli_env().await;
                }
                let dummy_info = ClientApplyInfo {
                    base_url: "http://127.0.0.1:8990".to_string(),
                    api_key: String::new(),
                    model: "claude-sonnet-4.5".to_string(),
                    effort: String::new(),
                    models: Vec::new(),
                };
                for target in proxy_client_backup_targets() {
                    let _ = restore_proxy_client(&target, &dummy_info, &|_| {}).await;
                }
                let _ = spawn_blocking(wipe_local_data).await;
                let _ = tx.send(SettingsMsg::ResetDone);
                repaint();
            });
        }
    }
}

fn setting_row(ui: &mut egui::Ui, label: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_wrapped(|ui| {
        ui.add_sized(
            [115.0, 22.0],
            egui::Label::new(RichText::new(label).size(13.0)),
        );
        add_contents(ui);
    });
    ui.add_space(4.0);
}

fn tips_box(ui: &mut egui::Ui, pal: &crate::ui::theme::ThemePalette, tips: &[&str]) {
    ui.add_space(6.0);
    Frame::new()
        .fill(pal.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for tip in tips {
                ui.label(RichText::new(format!("• {tip}")).size(12.0).color(pal.text_muted));
            }
        });
}

fn is_valid_hex(c: &str) -> bool {
    let b = c.trim().as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|ch| ch.is_ascii_hexdigit())
}

fn next_refresh_text(at: Option<i64>) -> String {
    let Some(target) = at else {
        return "未开启，不会自动执行".to_string();
    };
    let rem = target - now_ms();
    if rem <= 0 {
        return "本轮正在执行…".to_string();
    }
    let minutes = rem / 60_000;
    let seconds = (rem % 60_000) / 1000;
    let countdown = if minutes > 0 {
        format!("{minutes} 分 {seconds} 秒后")
    } else {
        format!("{seconds} 秒后")
    };
    format!("下次刷新 {}（{countdown}）", format_checked_at(Some(target)))
}

fn describe_backup_cycle(c: &BackupCycle) -> String {
    let time = format!("{:02}:{:02}", c.hour, c.minute);
    match c.cycle_type.as_str() {
        "day" => format!("每天 {time} 执行一次"),
        "nDays" => format!("每隔 {} 天的 {time} 执行一次", c.n),
        "hour" => format!("每小时的第 {} 分钟执行一次", c.minute),
        "nHours" => {
            if c.minute > 0 {
                format!("每隔 {} 小时 {} 分钟执行一次", c.n, c.minute)
            } else {
                format!("每隔 {} 小时执行一次", c.n)
            }
        }
        "nMinutes" => format!("每隔 {} 分钟执行一次", c.n),
        "week" => {
            let wd = WEEKDAY_LABELS
                .get(c.weekday as usize)
                .copied()
                .unwrap_or("周一");
            format!("每{wd} {time} 执行一次")
        }
        "month" => format!(
            "每月 {} 号 {time} 执行一次{}",
            c.day,
            if c.day > 28 {
                "（当月没有这一天时取最后一天）"
            } else {
                ""
            }
        ),
        _ => format!("每隔 {} 分钟执行一次", c.n),
    }
}

fn relaunch_app() {
    let exe = std::env::current_exe().ok();
    crate::shutdown_cleanup();
    if let Some(path) = exe {
        let mut cmd = std::process::Command::new(path);
        crate::util_child_env::apply_clean_env(&mut cmd);
        let _ = cmd.spawn();
    }
    std::process::exit(0);
}
