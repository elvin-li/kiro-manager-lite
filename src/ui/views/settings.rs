use crate::accounts::scheduler::scheduler_snapshot as account_scheduler_snapshot;
use crate::backup::scheduler::{backup_status, run_backup_now};
use crate::backup::{
    apply_backup, build_backup_result, parse_backup_bytes, summarize_backup, wipe_local_data,
    DataFile,
};
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_file;
use crate::gateway::scheduler::scheduler_snapshot as key_scheduler_snapshot;
use crate::gateway::{disable_gateway, load_keys};
use crate::i18n::{
    current_language, detect_system_languages, language_meta, resolve_language_setting, t, t_fmt,
    LANGUAGES,
};
use crate::kiro::cli_env::{kiro_cli_env_written, remove_kiro_cli_env};
use crate::kiro::machine_id::restore_machine_id;
use crate::kiro::permissions::{disable_shell_auto_approve, get_shell_auto_approve_status};
use crate::net::cloud::{active_cloud_mode, cloud_mode, probe_cloud_mode, test_cloud_connection};
use crate::proxy::clients::{restore_proxy_client, ClientApplyInfo};
use crate::runtime::{spawn, spawn_blocking};
use crate::store::{
    confirm_cloud, delete_custom_cloud_url, export_local_key_to_path, get_backup_dir, get_data_dir,
    get_machine_id_backup, get_settings, has_pre_rust_backup, import_local_key_from_path,
    normalize_cloud_origin, proxy_client_backup_targets, remove_pre_rust_backup, set_settings,
    upsert_custom_cloud_url,
};
use crate::types::{
    normalize_backup_cycle, normalize_backup_keep, normalize_portal_locale,
    normalize_retry_statuses, AppSettings, BackupCycle, BackupScheduleStatus, CloudConfirmation,
    CloudTestResult, DataBackupSummary, BACKUP_KEEP_MAX, BACKUP_KEEP_MIN,
    BACKUP_MIN_INTERVAL_MINUTES, CLOUD_PRESETS, DEFAULT_CLOUD_URL, DEFAULT_PORTAL_LOCALE,
    DEFAULT_REGION,
};
use crate::ui::helpers::{
    copy_to_clipboard, format_checked_at, format_full_datetime, pick_open_file,
};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{parse_hex_color, TagColor, ThemePalette};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::views::tools::{
    solid_danger_button, RECOMMENDED_RETRY_STATUSES, RETRYABLE_STATUS_OPTIONS,
};
use crate::ui::widgets::{
    ant_button, ant_checkbox_indeterminate, ant_select_btn, ant_switch, ant_tag, chip_toggle,
    modal_window, section_card, strong, BtnKind, BtnSize,
};
use crate::utils::now_ms;
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Sense,
    Stroke, Vec2,
};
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

const CLOUD_GUIDE_URL: &str =
    "https://github.com/lucks-cloud/kiro-manager-lite/blob/main/cloud-services/README.md";

enum CloudDialogMode {
    Add,
    Edit,
    Delete,
}

enum SettingsMsg {
    BackupStatus(BackupScheduleStatus),
    BackupRan(BackupScheduleStatus),
    ExportDone(Result<bool, String>),
    KeyExported(Result<bool, String>),
    KeyImported(Result<bool, String>),
    PreRustCleaned(Result<bool, String>),
    ImportPicked(Result<Option<(DataFile, DataBackupSummary)>, String>),
    ImportApplied(Result<(), String>),
    ResetDone,
    CloudTestDone(CloudTestResult),
    CloudConfirmDone(Result<AppSettings, String>),
    CloudUrlSaved {
        action: &'static str,
        res: Result<(AppSettings, String), String>,
    },
}

pub struct SettingsViewState {
    initialized: bool,
    tx: Sender<SettingsMsg>,
    rx: Receiver<SettingsMsg>,

    system_language_label: &'static str,

    custom_color_draft: String,
    last_primary_color: String,

    enterprise_url_draft: String,
    enterprise_region_draft: String,
    last_enterprise_url: String,
    last_enterprise_region: String,

    proxy_draft: String,
    last_proxy_url: String,

    // Cloud forwarding state
    cloud_testing: bool,
    cloud_test_feedback: Option<CloudTestResult>,
    cloud_confirm_pending: Option<CloudConfirmation>,
    cloud_confirm_saving: bool,
    cloud_confirm_error: Option<String>,
    cloud_dialog_open: bool,
    cloud_dialog_mode: CloudDialogMode,
    cloud_dialog_original: String,
    cloud_dialog_draft: String,
    cloud_dialog_saving: bool,
    cloud_dialog_error: Option<String>,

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
    key_busy: bool,
    resetting: bool,

    import_preview: Option<(DataFile, DataBackupSummary)>,
    reset_confirm_open: bool,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let s = get_settings();
        let sys_tags = detect_system_languages();
        let sys_code = resolve_language_setting("system", &sys_tags);
        let sys_label = language_meta(sys_code).label;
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
            system_language_label: sys_label,
            custom_color_draft: s.primary_color.clone(),
            last_primary_color: s.primary_color.clone(),
            enterprise_url_draft: s.enterprise_start_url.clone(),
            enterprise_region_draft: s.enterprise_region.clone(),
            last_enterprise_url: s.enterprise_start_url.clone(),
            last_enterprise_region: s.enterprise_region.clone(),
            proxy_draft: s.proxy_url.clone(),
            last_proxy_url: s.proxy_url.clone(),
            cloud_testing: false,
            cloud_test_feedback: None,
            cloud_confirm_pending: None,
            cloud_confirm_saving: false,
            cloud_confirm_error: None,
            cloud_dialog_open: false,
            cloud_dialog_mode: CloudDialogMode::Add,
            cloud_dialog_original: String::new(),
            cloud_dialog_draft: String::new(),
            cloud_dialog_saving: false,
            cloud_dialog_error: None,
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
            key_busy: false,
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
                SettingsMsg::KeyExported(res) => {
                    self.key_busy = false;
                    match res {
                        Ok(true) => toast("success", "已导出恢复密钥"),
                        Ok(false) => {}
                        Err(e) => toast("error", format!("导出恢复密钥失败：{e}")),
                    }
                }
                SettingsMsg::KeyImported(res) => {
                    self.key_busy = false;
                    match res {
                        Ok(true) => {
                            shared.push(UiAction::ApplyThemeSettings);
                            toast("success", "恢复密钥已导入，已刷新账号列表（建议重启应用以确保全部状态同步）");
                        }
                        Ok(false) => {}
                        Err(e) => toast("error", format!("导入恢复密钥失败：{e}")),
                    }
                }
                SettingsMsg::PreRustCleaned(res) => {
                    self.key_busy = false;
                    match res {
                        Ok(true) => toast("success", "已清理旧版迁移快照"),
                        Ok(false) => toast("info", "未发现旧版迁移快照"),
                        Err(e) => toast("error", format!("清理旧版迁移快照失败：{e}")),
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
                SettingsMsg::CloudTestDone(res) => {
                    self.cloud_testing = false;
                    if res.ok {
                        let ms_s = res.latency_ms.unwrap_or(0).to_string();
                        let mode_s = res.mode.as_deref().unwrap_or("relay");
                        let mode_lbl = if mode_s == "direct" {
                            t("settings.cloudDirect")
                        } else {
                            t("settings.cloudRelay")
                        };
                        toast(
                            "success",
                            format!(
                                "{} [{mode_lbl}]",
                                t_fmt("settings.cloudConnected", &[("ms", ms_s.as_str())])
                            ),
                        );
                    } else {
                        let err = res.error.as_deref().unwrap_or("");
                        let msg = if err.is_empty() {
                            t("settings.cloudFailed")
                        } else {
                            format!("{}: {err}", t("settings.cloudFailed"))
                        };
                        toast("error", msg);
                    }
                    self.cloud_test_feedback = Some(res);
                }
                SettingsMsg::CloudConfirmDone(res) => {
                    self.cloud_confirm_saving = false;
                    match res {
                        Ok(updated) => {
                            self.cloud_confirm_pending = None;
                            self.cloud_confirm_error = None;
                            crate::apply_runtime_settings(&updated);
                            shared.push(UiAction::ApplyThemeSettings);
                            toast("success", t("settings.cloudSaved"));
                        }
                        Err(e) => {
                            self.cloud_confirm_error = Some(e);
                        }
                    }
                }
                SettingsMsg::CloudUrlSaved { action, res } => {
                    self.cloud_dialog_saving = false;
                    match res {
                        Ok((updated, mode)) => {
                            self.cloud_dialog_open = false;
                            self.cloud_dialog_error = None;
                            crate::apply_runtime_settings(&updated);
                            shared.push(UiAction::ApplyThemeSettings);
                            let mode_lbl = if mode == "direct" {
                                t("settings.cloudDirect")
                            } else {
                                t("settings.cloudRelay")
                            };
                            if action == "delete" {
                                toast("success", t("settings.cloudDeleted"));
                            } else {
                                toast("success", format!("{} [{mode_lbl}]", t("settings.cloudSaved")));
                            }
                        }
                        Err(e) => {
                            self.cloud_dialog_error = Some(e);
                        }
                    }
                }
            }
        }
    }

    fn save_patch(&self, patch: Value, shared: &mut UiShared<'_>) -> AppSettings {
        let updated = set_settings(patch);
        crate::apply_runtime_settings(&updated);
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
        ui.add_space(16.0);
        self.show_account_refresh_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_apikey_refresh_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_network_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_cloud_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_portal_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_import_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_tray_card(ui, &s, shared);
        ui.add_space(16.0);
        self.show_data_card(ui, shared);
        ui.add_space(16.0);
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
            settings_card_header(ui, pal, &t("settings.appearanceTitle"), |_| {});

            // Language selector
            setting_row(ui, pal, &t("settings.language"), |ui| {
                let sys_lbl = t_fmt(
                    "settings.languageSystem",
                    &[("name", self.system_language_label)],
                );
                let cur_lang_lbl = if s.language == "system" {
                    sys_lbl.clone()
                } else {
                    LANGUAGES
                        .iter()
                        .find(|l| l.code == s.language)
                        .map(|l| l.label.to_string())
                        .unwrap_or_else(|| s.language.clone())
                };
                let lang_resp = ant_select_btn(
                    ui,
                    pal,
                    &cur_lang_lbl,
                    Some(240.0),
                    BtnSize::Middle,
                    None,
                    false,
                );
                egui::Popup::menu(&lang_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(240.0);
                        if ui
                            .selectable_label(s.language == "system", &sys_lbl)
                            .clicked()
                        {
                            self.save_patch(json!({ "language": "system" }), shared);
                            ui.close();
                        }
                        for lang in LANGUAGES {
                            if ui
                                .selectable_label(s.language == lang.code, lang.label)
                                .clicked()
                            {
                                self.save_patch(json!({ "language": lang.code }), shared);
                                ui.close();
                            }
                        }
                    });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t("settings.languageHint"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Theme Mode
            setting_row(ui, pal, &t("settings.themeMode"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                    for (val, lbl_key) in [
                        ("auto", "settings.themeAuto"),
                        ("light", "settings.themeLight"),
                        ("dark", "settings.themeDark"),
                    ] {
                        let sel = s.theme_mode == val;
                        let lbl = t(lbl_key);
                        if choice_card(ui, pal, sel, &lbl, |painter, rect, col| {
                            draw_theme_mode_icon(painter, rect.center(), val, col, pal.bg_card);
                        })
                        .clicked()
                        {
                            self.save_patch(json!({ "themeMode": val }), shared);
                        }
                    }
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t("settings.themeModeHint"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Primary Color Choice Cards
            setting_row(ui, pal, &t("settings.primaryColor"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                    for (hex, _fallback) in COLOR_PRESETS {
                        let lbl_key = match hex {
                            "#7c3aed" => "settings.colorViolet",
                            "#1677ff" => "settings.colorSkyBlue",
                            "#13c2c2" => "settings.colorCyan",
                            "#52c41a" => "settings.colorEmerald",
                            "#fa8c16" => "settings.colorAmber",
                            "#eb2f96" => "settings.colorSakura",
                            "#f5222d" => "settings.colorVermilion",
                            _ => "settings.colorViolet",
                        };
                        let label = t(lbl_key);
                        let c = parse_hex_color(hex, pal.primary);
                        let sel = s.primary_color.eq_ignore_ascii_case(hex);
                        if choice_card(ui, pal, sel, &label, |painter, rect, _| {
                            let sw = Rect::from_center_size(rect.center(), vec2(30.0, 18.0));
                            painter.rect_filled(sw, CornerRadius::same(5), c);
                        })
                        .clicked()
                        {
                            self.custom_color_draft = hex.to_string();
                            self.save_patch(json!({ "primaryColor": hex }), shared);
                        }
                    }
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t("settings.primaryColorHint"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Custom Color Hex
            setting_row(ui, pal, "自定义颜色", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let preview = parse_hex_color(&self.custom_color_draft, pal.primary);
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(22.0, 22.0), egui::Sense::hover());
                    ui.painter().rect(
                        rect,
                        CornerRadius::same(6),
                        preview,
                        Stroke::new(1.0, pal.border_control),
                        egui::StrokeKind::Inside,
                    );
                    ant_text_input(ui, pal, &mut self.custom_color_draft, "#7c3aed", 110.0);
                    let valid = is_valid_hex(&self.custom_color_draft);
                    ui.add_enabled_ui(valid, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "应用颜色",
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            let hex = self.custom_color_draft.trim().to_ascii_lowercase();
                            self.save_patch(json!({ "primaryColor": hex }), shared);
                            toast("success", "主题色已更新");
                        }
                    });
                    if !valid && !self.custom_color_draft.trim().is_empty() {
                        ui.label(RichText::new("请输入 #RRGGBB").size(12.0).color(pal.danger));
                    }
                });
            });

            // Layout Mode
            setting_row(ui, pal, &t("settings.layoutMode"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
                    for (val, lbl_key) in [
                        ("side", "settings.layoutSide"),
                        ("top", "settings.layoutTop"),
                    ] {
                        let sel = s.layout_mode == val;
                        let lbl = t(lbl_key);
                        if choice_card(ui, pal, sel, &lbl, |painter, rect, col| {
                            draw_layout_mode_icon(painter, rect.center(), val, col);
                        })
                        .clicked()
                        {
                            self.save_patch(json!({ "layoutMode": val }), shared);
                        }
                    }
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t("settings.layoutModeHint"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            // Component Size
            setting_row(ui, pal, &t("settings.componentSize"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    let middle_lbl = t("settings.sizeDefault");
                    let large_lbl = t("settings.sizeLarge");
                    for (val, lbl) in [
                        ("small", "紧凑"),
                        ("middle", middle_lbl.as_str()),
                        ("large", large_lbl.as_str()),
                    ] {
                        let selected = if val == "middle" {
                            s.component_size == "middle" || s.component_size == "default"
                        } else {
                            s.component_size == val
                        };
                        if ant_radio(ui, pal, selected, lbl).clicked() {
                            self.save_patch(json!({ "componentSize": val }), shared);
                        }
                    }
                });
            });

            // Privacy Mode
            setting_row(ui, pal, &t("settings.privacyMode"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut pm = s.privacy_mode;
                    if ant_switch(ui, pal, &mut pm).changed() {
                        self.save_patch(json!({ "privacyMode": pm }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.privacyModeHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "账号打码字段", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for (field, label) in ACCOUNT_PRIVACY_OPTIONS {
                        let locked = field == "email";
                        let mut checked =
                            locked || s.account_privacy_fields.iter().any(|f| f == field);
                        if ant_checkbox_indeterminate(ui, pal, &mut checked, false, label, !locked)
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
            });

            setting_row(ui, pal, "Key 打码字段", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for (field, label) in KEY_PRIVACY_OPTIONS {
                        let locked = field == "apiKey";
                        let mut checked =
                            locked || s.key_privacy_fields.iter().any(|f| f == field);
                        if ant_checkbox_indeterminate(ui, pal, &mut checked, false, label, !locked)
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
            });

            // Usage Precision & Login Private Mode
            setting_row(ui, pal, &t("settings.usagePrecision"), |ui| {
                let mut up = s.usage_precision;
                if ant_switch(ui, pal, &mut up).changed() {
                    self.save_patch(json!({ "usagePrecision": up }), shared);
                }
            });

            setting_row(ui, pal, "无痕登录", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut lp = s.login_private_mode;
                    if ant_switch(ui, pal, &mut lp).changed() {
                        self.save_patch(json!({ "loginPrivateMode": lp }), shared);
                    }
                    ui.label(
                        RichText::new("在线登录默认打开无痕/隐私浏览器窗口")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            // Enterprise SSO Defaults
            setting_row(ui, pal, "Enterprise URL", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ant_text_input(
                        ui,
                        pal,
                        &mut self.enterprise_url_draft,
                        "https://your-org.awsapps.com/start",
                        280.0,
                    );
                    if ant_button(ui, pal, "保存", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        let url = self.enterprise_url_draft.trim().to_string();
                        self.last_enterprise_url = url.clone();
                        self.save_patch(json!({ "enterpriseStartUrl": url }), shared);
                        toast("success", "Enterprise Start URL 已保存");
                    }
                });
            });

            setting_row(ui, pal, "Enterprise 区域", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let reg_resp = ant_select_btn(
                        ui,
                        pal,
                        &self.enterprise_region_draft,
                        Some(148.0),
                        BtnSize::Middle,
                        None,
                        false,
                    );
                    egui::Popup::menu(&reg_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(148.0);
                            for reg in ENTERPRISE_REGIONS {
                                if ui
                                    .selectable_label(self.enterprise_region_draft == reg, reg)
                                    .clicked()
                                {
                                    self.enterprise_region_draft = reg.to_string();
                                    self.last_enterprise_region = reg.to_string();
                                    self.save_patch(json!({ "enterpriseRegion": reg }), shared);
                                    ui.close();
                                }
                            }
                        });
                    ant_text_input(
                        ui,
                        pal,
                        &mut self.enterprise_region_draft,
                        DEFAULT_REGION,
                        130.0,
                    );
                    if ant_button(ui, pal, "保存", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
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
            settings_card_header(ui, pal, &t("settings.accountRefreshTitle"), |ui| {
                if ant_button(
                    ui,
                    pal,
                    &t("settings.taskManager"),
                    BtnKind::Link,
                    BtnSize::Small,
                    Some(Icon::FileText),
                )
                .clicked()
                {
                    shared.push(UiAction::OpenRefreshLogs {
                        scope: "account".to_string(),
                    });
                }
            });

            setting_row(ui, pal, &t("settings.autoRefreshKey"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.auto_refresh;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "autoRefresh": v }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.autoRefreshKeyHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, &t("settings.proactiveRenewal"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.proactive_renewal_enabled;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "proactiveRenewalEnabled": v }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.proactiveRenewalHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, &t("settings.autoRefreshUsage"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.auto_refresh_usage;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "autoRefreshUsage": v }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.autoRefreshUsageHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, &t("settings.skipExhausted"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let mut v = s.skip_exhausted_account_key;
                        if ant_switch(ui, pal, &mut v).changed() {
                            self.save_patch(json!({ "skipExhaustedAccountKey": v }), shared);
                        }
                        ui.label(RichText::new(t("settings.skipExhaustedKey")).size(13.0));
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let mut v = s.skip_exhausted_account_usage;
                        if ant_switch(ui, pal, &mut v).changed() {
                            self.save_patch(json!({ "skipExhaustedAccountUsage": v }), shared);
                        }
                        ui.label(RichText::new(t("settings.skipExhaustedCredits")).size(13.0));
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t("settings.skipExhaustedHint"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, pal, "密钥刷新间隔", |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.key_refresh_interval.clamp(1, 600);
                    ui.add_enabled_ui(s.auto_refresh, |ui| {
                        let r = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut v).range(1..=600).speed(1.0),
                            176.0,
                            None,
                            Some("分钟"),
                        );
                        if r.changed() || r.lost_focus() {
                            let clamped = v.clamp(1, 600);
                            if clamped != s.key_refresh_interval {
                                self.save_patch(json!({ "keyRefreshInterval": clamped }), shared);
                            }
                        }
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            RichText::new("多久检查一次即将过期的密钥")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                        ui.label(
                            RichText::new(next_refresh_text(sched.next_key_refresh_at))
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    });
                });
            });

            setting_row(ui, pal, "用量刷新间隔", |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.usage_refresh_interval.clamp(1, 600);
                    ui.add_enabled_ui(s.auto_refresh_usage, |ui| {
                        let r = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut v).range(1..=600).speed(1.0),
                            176.0,
                            None,
                            Some("分钟"),
                        );
                        if r.changed() || r.lost_focus() {
                            let clamped = v.clamp(1, 600);
                            if clamped != s.usage_refresh_interval {
                                self.save_patch(json!({ "usageRefreshInterval": clamped }), shared);
                            }
                        }
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            RichText::new("多久拉取一次积分用量与订阅信息")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                        ui.label(
                            RichText::new(next_refresh_text(sched.next_usage_refresh_at))
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    });
                });
            });

            setting_row(ui, pal, "批量并发", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.concurrency.clamp(1, 20);
                    let r = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut v).range(1..=20).speed(0.2),
                        176.0,
                        None,
                        None,
                    );
                    if r.changed() || r.lost_focus() {
                        let clamped = v.clamp(1, 20);
                        if clamped != s.concurrency {
                            self.save_patch(json!({ "concurrency": clamped }), shared);
                        }
                    }
                    ui.label(
                        RichText::new("并发过高容易被限流")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "频率限制", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label("每刷新");
                    let mut every = s.refresh_throttle_every.clamp(1, 10_000);
                    let r1 = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut every)
                            .range(1..=10_000)
                            .speed(1.0),
                        126.0,
                        None,
                        Some("个"),
                    );
                    if r1.changed() || r1.lost_focus() {
                        let clamped = every.clamp(1, 10_000);
                        if clamped != s.refresh_throttle_every {
                            self.save_patch(json!({ "refreshThrottleEvery": clamped }), shared);
                        }
                    }
                    ui.label("等待");
                    let mut wait = s.refresh_throttle_wait_seconds.clamp(0, 3_600);
                    let r2 = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut wait).range(0..=3_600).speed(1.0),
                        126.0,
                        None,
                        Some("秒"),
                    );
                    if r2.changed() || r2.lost_focus() {
                        let clamped = wait.clamp(0, 3_600);
                        if clamped != s.refresh_throttle_wait_seconds {
                            self.save_patch(
                                json!({ "refreshThrottleWaitSeconds": clamped }),
                                shared,
                            );
                        }
                    }
                    ui.label("再继续");
                    ui.label(
                        RichText::new("等待填 0 表示不限制")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "删除前确认", |ui| {
                let mut v = s.confirm_before_delete;
                if ant_switch(ui, pal, &mut v).changed() {
                    self.save_patch(json!({ "confirmBeforeDelete": v }), shared);
                }
            });

            tips_box(
                ui,
                pal,
                &[
                    "自动刷新密钥只处理 30 分钟内即将过期的账号，自动刷新用量覆盖全部非封禁、凭证未失效的账号，都从最久未检查的账号开始往下刷；刷新节奏只由批量并发与上面的频率限制决定。",
                    "密钥刷新与用量刷新各走一条通道、各自计时，可以同时进行；同一个账号不会同时被两边刷新。",
                    "账号很多时建议把用量刷新间隔调大一些，全量拉取用量的请求量随账号数线性增长。",
                    "主动续期只对 IDE 当前激活的那一个账号维护定时器，续期成功后写回磁盘并刷新界面；该账号一旦不再是 IDE 当前账号就自动停止。",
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
            settings_card_header(ui, pal, &t("settings.apiKeyRefreshTitle"), |ui| {
                if ant_button(
                    ui,
                    pal,
                    &t("settings.taskManager"),
                    BtnKind::Link,
                    BtnSize::Small,
                    Some(Icon::FileText),
                )
                .clicked()
                {
                    shared.push(UiAction::OpenRefreshLogs {
                        scope: "apikey".to_string(),
                    });
                }
            });

            setting_row(ui, pal, &t("settings.autoRefreshUsage"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.auto_refresh_api_key_usage;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "autoRefreshApiKeyUsage": v }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.apiKeyAutoRefreshUsageHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, &t("settings.skipExhausted"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.skip_exhausted_key_usage;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "skipExhaustedKeyUsage": v }), shared);
                    }
                    ui.label(
                        RichText::new(t("settings.apiKeySkipExhaustedHint"))
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, &t("settings.usageApi"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    for (val, lbl_key) in [
                        ("management", "settings.usageApiManagementRecommended"),
                        ("rest", "settings.usageApiRest"),
                        ("cbor", "settings.usageApiCbor"),
                    ] {
                        let lbl = t(lbl_key);
                        if ant_radio(ui, pal, s.key_usage_api_type == val, &lbl).clicked() {
                            self.save_patch(json!({ "keyUsageApiType": val }), shared);
                        }
                    }
                });
            });

            setting_row(ui, pal, "用量刷新间隔", |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.api_key_usage_refresh_interval.clamp(1, 600);
                    ui.add_enabled_ui(s.auto_refresh_api_key_usage, |ui| {
                        let r = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut v).range(1..=600).speed(1.0),
                            176.0,
                            None,
                            Some("分钟"),
                        );
                        if r.changed() || r.lost_focus() {
                            let clamped = v.clamp(1, 600);
                            if clamped != s.api_key_usage_refresh_interval {
                                self.save_patch(
                                    json!({ "apiKeyUsageRefreshInterval": clamped }),
                                    shared,
                                );
                            }
                        }
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            RichText::new("默认每 5 分钟同步一次")
                                .size(12.5)
                                .color(pal.text_muted),
                        );
                        ui.label(
                            RichText::new(next_refresh_text(sched.next_usage_refresh_at))
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    });
                });
            });

            setting_row(ui, pal, "批量并发", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.api_key_refresh_concurrency.clamp(1, 20);
                    let r = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut v).range(1..=20).speed(0.2),
                        176.0,
                        None,
                        None,
                    );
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
                        RichText::new("每批同时同步的 API Key 数量，并发过高容易被限流")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "频率限制", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label("每刷新");
                    let mut every = s.api_key_throttle_every.clamp(1, 10_000);
                    let r1 = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut every)
                            .range(1..=10_000)
                            .speed(1.0),
                        126.0,
                        None,
                        Some("个"),
                    );
                    if r1.changed() || r1.lost_focus() {
                        let clamped = every.clamp(1, 10_000);
                        if clamped != s.api_key_throttle_every {
                            self.save_patch(json!({ "apiKeyThrottleEvery": clamped }), shared);
                        }
                    }
                    ui.label("等待");
                    let mut wait = s.api_key_throttle_wait_seconds.clamp(0, 3_600);
                    let r2 = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut wait).range(0..=3_600).speed(1.0),
                        126.0,
                        None,
                        Some("秒"),
                    );
                    if r2.changed() || r2.lost_focus() {
                        let clamped = wait.clamp(0, 3_600);
                        if clamped != s.api_key_throttle_wait_seconds {
                            self.save_patch(
                                json!({ "apiKeyThrottleWaitSeconds": clamped }),
                                shared,
                            );
                        }
                    }
                    ui.label("再继续");
                    ui.label(
                        RichText::new("等待填 0 表示不限制")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "删除前确认", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.confirm_before_delete_api_key;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "confirmBeforeDeleteApiKey": v }), shared);
                    }
                    ui.label(
                        RichText::new("删除 API Key 前弹出二次确认")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            subtle_divider(ui, pal);
            ui.add_space(10.0);

            setting_row(ui, pal, "网关自动重试", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.gateway_auto_retry_throttle;
                    if ant_switch(ui, pal, &mut v).changed() {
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
                    ui.label(
                        RichText::new("API Key 网关遇限流/瞬时错误自动等待重发")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            ui.add_enabled_ui(s.gateway_auto_retry_throttle, |ui| {
                setting_row(ui, pal, "重试策略", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label("最多重试");
                        let r1 = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut self.gateway_attempts_draft)
                                .range(1..=100)
                                .speed(0.2),
                            110.0,
                            None,
                            Some("次"),
                        );
                        if r1.changed() || r1.lost_focus() {
                            let c = self.gateway_attempts_draft.clamp(1, 100);
                            self.gateway_attempts_draft = c;
                            if c != s.gateway_retry_max_attempts {
                                self.last_gateway_attempts = c;
                                self.save_patch(json!({ "gatewayRetryMaxAttempts": c }), shared);
                            }
                        }
                        ui.label("间隔");
                        let r2 = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut self.gateway_delay_draft)
                                .range(0..=60_000)
                                .speed(10.0),
                            126.0,
                            None,
                            Some("ms"),
                        );
                        if r2.changed() || r2.lost_focus() {
                            let c = self.gateway_delay_draft.clamp(0, 60_000);
                            self.gateway_delay_draft = c;
                            if c != s.gateway_retry_delay_ms {
                                self.last_gateway_delay = c;
                                self.save_patch(json!({ "gatewayRetryDelayMs": c }), shared);
                            }
                        }
                        if ant_button(
                            ui,
                            pal,
                            "恢复推荐",
                            BtnKind::Link,
                            BtnSize::Small,
                            None,
                        )
                        .clicked()
                        {
                            self.save_patch(
                                json!({ "gatewayRetryStatuses": RECOMMENDED_RETRY_STATUSES }),
                                shared,
                            );
                            toast("success", "已恢复推荐状态码");
                        }
                    });
                });

                setting_row(ui, pal, "触发状态码", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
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

            tips_box(
                ui,
                pal,
                &[
                    "首次开启或距离上次同步已超过间隔时，会在应用启动后自动补跑一轮；进度与等待倒计时显示在顶部进度条上，可随时终止。",
                    "自动同步从最久未检查的 Key 开始往下刷，凭证失效的会跳过。",
                    "频率限制对手动和自动同步都生效，与批量并发无关；同步失败会保留上次成功的订阅与额度，仅更新错误状态。",
                ],
            );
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
            settings_card_header(ui, pal, &t("settings.proxyTitle"), |_| {});

            setting_row(ui, pal, &t("settings.usageApi"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    for (val, lbl_key) in [
                        ("rest", "settings.usageApiRestRecommended"),
                        ("cbor", "settings.usageApiCbor"),
                    ] {
                        let lbl = t(lbl_key);
                        if ant_radio(ui, pal, s.usage_api_type == val, &lbl).clicked() {
                            self.save_patch(json!({ "usageApiType": val }), shared);
                        }
                    }
                });
            });

            setting_row(ui, pal, &t("settings.proxyEnabled"), |ui| {
                let mut v = s.proxy_enabled;
                if ant_switch(ui, pal, &mut v).changed() {
                    self.save_patch(json!({ "proxyEnabled": v }), shared);
                }
            });

            setting_row(ui, pal, &t("settings.proxyUrl"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let resp = ant_text_input(
                        ui,
                        pal,
                        &mut self.proxy_draft,
                        "http://127.0.0.1:7890",
                        290.0,
                    );
                    let enter =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ant_button(
                        ui,
                        pal,
                        &t("common.save"),
                        BtnKind::Primary,
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                        || enter
                    {
                        let trimmed = self.proxy_draft.trim().to_string();
                        self.last_proxy_url = trimmed.clone();
                        self.save_patch(json!({ "proxyUrl": trimmed }), shared);
                        toast("success", t("settings.proxySaved"));
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t("settings.proxyTipFallback"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });
        });
    }

    fn start_cloud_test(&mut self, origin: String) {
        if self.cloud_testing {
            return;
        }
        self.cloud_testing = true;
        let tx = self.tx.clone();
        spawn(async move {
            let res = test_cloud_connection(&origin).await;
            let _ = tx.send(SettingsMsg::CloudTestDone(res));
            repaint();
        });
    }

    fn ask_cloud_confirm(&mut self, origin: String, s: &AppSettings) {
        if self.cloud_confirm_saving || self.cloud_confirm_pending.is_some() {
            return;
        }
        if s.cloud_enabled && origin == s.cloud_url {
            return;
        }
        self.cloud_confirm_error = None;
        self.cloud_confirm_pending = Some(CloudConfirmation {
            origin,
            previous: s.cloud_url.clone(),
            was_enabled: s.cloud_enabled,
        });
    }

    fn open_cloud_dialog(&mut self, mode: CloudDialogMode, url: String) {
        self.cloud_dialog_mode = mode;
        self.cloud_dialog_original = url.clone();
        self.cloud_dialog_draft = url;
        self.cloud_dialog_error = None;
        self.cloud_dialog_saving = false;
        self.cloud_dialog_open = true;
    }

    fn show_cloud_card(
        &mut self,
        ui: &mut egui::Ui,
        s: &AppSettings,
        shared: &mut UiShared<'_>,
    ) {
        let pal = shared.palette;
        let busy = self.cloud_testing || self.cloud_confirm_saving || self.cloud_dialog_saving;
        let active_mode = active_cloud_mode(&s.cloud_url, &s.cloud_custom_modes);

        section_card(ui, pal, |ui| {
            settings_card_header(ui, pal, &t("settings.cloudTitle"), |ui| {
                let (m_lbl, m_tag) = if active_mode == "direct" {
                    (t("settings.cloudDirect"), TagColor::Purple)
                } else {
                    (t("settings.cloudRelay"), TagColor::Processing)
                };
                ant_tag(ui, pal, &m_lbl, m_tag);
            });

            // Enable switch
            setting_row(ui, pal, &t("settings.cloudEnabled"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.cloud_enabled;
                    let mut toggled = false;
                    ui.add_enabled_ui(!busy, |ui| {
                        if ant_switch(ui, pal, &mut v).changed() {
                            toggled = true;
                        }
                    });
                    if toggled {
                        if v {
                            self.ask_cloud_confirm(s.cloud_url.clone(), s);
                        } else {
                            self.cloud_confirm_pending = None;
                            self.save_patch(json!({ "cloudEnabled": false }), shared);
                        }
                    }
                    ui.label(
                        RichText::new(if active_mode == "direct" {
                            t("settings.cloudDirectHint")
                        } else {
                            t("settings.cloudRelayHint")
                        })
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                });
            });

            // Cloud URL dropdown + Test button
            setting_row(ui, pal, &t("settings.cloudUrl"), |ui| {
                let mut select_origin: Option<String> = None;
                let mut edit_url: Option<String> = None;
                let mut delete_url: Option<String> = None;
                let mut open_add = false;

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    ui.add_enabled_ui(!busy, |ui| {
                        let sel_resp = ant_select_btn(
                            ui,
                            pal,
                            &s.cloud_url,
                            Some(300.0),
                            BtnSize::Middle,
                            None,
                            false,
                        );
                        egui::Popup::menu(&sel_resp)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(340.0);
                                ui.label(
                                    RichText::new(t("settings.cloudOfficial"))
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(2.0);
                                for &(preset_url, preset_mode) in CLOUD_PRESETS {
                                    ui.horizontal(|ui| {
                                        let is_sel = s.cloud_url == preset_url;
                                        if ui
                                            .selectable_label(is_sel, preset_url)
                                            .clicked()
                                        {
                                            select_origin = Some(preset_url.to_string());
                                            ui.close();
                                        }
                                        let (ml, mt) = if preset_mode == "direct" {
                                            (t("settings.cloudDirect"), TagColor::Purple)
                                        } else {
                                            (t("settings.cloudRelay"), TagColor::Processing)
                                        };
                                        ant_tag(ui, pal, &ml, mt);
                                    });
                                }

                                ui.add_space(6.0);
                                subtle_divider(ui, pal);
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(t("settings.cloudCustom"))
                                            .size(11.5)
                                            .color(pal.text_muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ant_button(
                                                ui,
                                                pal,
                                                &t("common.add"),
                                                BtnKind::Link,
                                                BtnSize::Small,
                                                Some(Icon::Plus),
                                            )
                                            .clicked()
                                            {
                                                open_add = true;
                                                ui.close();
                                            }
                                        },
                                    );
                                });
                                if s.cloud_custom_urls.is_empty() {
                                    ui.label(
                                        RichText::new(t("common.none"))
                                            .size(12.0)
                                            .color(pal.text_muted),
                                    );
                                } else {
                                    for custom_url in &s.cloud_custom_urls {
                                        let cmode =
                                            active_cloud_mode(custom_url, &s.cloud_custom_modes);
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let is_sel = s.cloud_url == *custom_url;
                                            if ui
                                                .selectable_label(is_sel, custom_url)
                                                .clicked()
                                            {
                                                select_origin = Some(custom_url.clone());
                                                ui.close();
                                            }
                                            let (ml, mt) = if cmode == "direct" {
                                                (t("settings.cloudDirect"), TagColor::Purple)
                                            } else {
                                                (t("settings.cloudRelay"), TagColor::Processing)
                                            };
                                            ant_tag(ui, pal, &ml, mt);
                                            if small_icon_btn(ui, pal, Icon::Edit, &t("common.edit"))
                                                .clicked()
                                            {
                                                edit_url = Some(custom_url.clone());
                                                ui.close();
                                            }
                                            if small_icon_btn(
                                                ui,
                                                pal,
                                                Icon::Trash,
                                                &t("common.delete"),
                                            )
                                            .clicked()
                                            {
                                                delete_url = Some(custom_url.clone());
                                                ui.close();
                                            }
                                        });
                                    }
                                }
                            });
                    });

                    ui.add_enabled_ui(!busy, |ui| {
                        let test_lbl = if self.cloud_testing {
                            t("settings.cloudTesting")
                        } else {
                            t("settings.cloudTest")
                        };
                        if ant_button(
                            ui,
                            pal,
                            &test_lbl,
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Activity),
                        )
                        .clicked()
                        {
                            self.start_cloud_test(s.cloud_url.clone());
                        }
                    });

                    if ant_button(
                        ui,
                        pal,
                        &t("common.add"),
                        BtnKind::Default,
                        BtnSize::Middle,
                        Some(Icon::Plus),
                    )
                    .clicked()
                    {
                        open_add = true;
                    }
                });

                if let Some(origin) = select_origin {
                    self.ask_cloud_confirm(origin, s);
                } else if open_add {
                    self.open_cloud_dialog(CloudDialogMode::Add, String::new());
                } else if let Some(u) = edit_url {
                    self.open_cloud_dialog(CloudDialogMode::Edit, u);
                } else if let Some(u) = delete_url {
                    self.open_cloud_dialog(CloudDialogMode::Delete, u);
                }

                // Inline preset quick chips with mode badges
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    for &(preset_url, preset_mode) in CLOUD_PRESETS {
                        let is_cur = s.cloud_url == preset_url;
                        let mode_lbl = if preset_mode == "direct" {
                            t("settings.cloudDirect")
                        } else {
                            t("settings.cloudRelay")
                        };
                        let chip_lbl = format!("{preset_url} · {mode_lbl}");
                        if chip_toggle(ui, pal, &chip_lbl, is_cur).clicked() && !busy {
                            self.ask_cloud_confirm(preset_url.to_string(), s);
                        }
                    }
                });

                // Inline test feedback
                if let Some(ref fb) = self.cloud_test_feedback {
                    ui.add_space(6.0);
                    if fb.ok {
                        let ms_s = fb.latency_ms.unwrap_or(0).to_string();
                        let mode_lbl = if fb.mode.as_deref() == Some("direct") {
                            t("settings.cloudDirect")
                        } else {
                            t("settings.cloudRelay")
                        };
                        ui.label(
                            RichText::new(format!(
                                "✓ {} · {} [{mode_lbl}]",
                                fb.origin,
                                t_fmt("settings.cloudConnected", &[("ms", ms_s.as_str())])
                            ))
                            .size(12.0)
                            .color(pal.success),
                        );
                    } else {
                        let err = fb.error.as_deref().unwrap_or("");
                        ui.label(
                            RichText::new(format!("✕ {} · {err}", fb.origin))
                                .size(12.0)
                                .color(pal.danger),
                        );
                    }
                }
            });

            let tip_purpose = t_fmt("settings.cloudPurpose", &[("guide", "")]);
            let tip_hint = t("settings.cloudHint");
            let tip_reconfirm = t("settings.cloudReconfirm");
            let tip_privacy = t("settings.cloudPrivacy");
            tips_box(
                ui,
                pal,
                &[
                    tip_purpose.as_str(),
                    tip_hint.as_str(),
                    tip_reconfirm.as_str(),
                    tip_privacy.as_str(),
                ],
            );
            ui.add_space(4.0);
            if ant_button(
                ui,
                pal,
                &t("settings.cloudGuide"),
                BtnKind::Link,
                BtnSize::Small,
                Some(Icon::ExternalLink),
            )
            .clicked()
            {
                let _ = open::that_detached(CLOUD_GUIDE_URL);
            }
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
            settings_card_header(ui, pal, &t("settings.browserTitle"), |_| {});

            setting_row(ui, pal, "浏览器地区", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let selected_label = if self.locale_custom_mode {
                        "自定义…".to_string()
                    } else {
                        PORTAL_LOCALE_PRESETS
                            .iter()
                            .find(|(v, _)| *v == current_locale)
                            .map(|(_, l)| (*l).to_string())
                            .unwrap_or_else(|| current_locale.to_string())
                    };
                    let loc_resp = ant_select_btn(
                        ui,
                        pal,
                        &selected_label,
                        Some(260.0),
                        BtnSize::Middle,
                        None,
                        false,
                    );
                    egui::Popup::menu(&loc_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(260.0);
                            for (val, label) in PORTAL_LOCALE_PRESETS {
                                if ui
                                    .selectable_label(
                                        !self.locale_custom_mode && current_locale == val,
                                        label,
                                    )
                                    .clicked()
                                {
                                    self.locale_custom_mode = false;
                                    self.locale_draft = val.to_string();
                                    self.last_locale = val.to_string();
                                    self.save_patch(json!({ "portalLocale": val }), shared);
                                    ui.close();
                                }
                            }
                            if ui
                                .selectable_label(self.locale_custom_mode, "自定义…")
                                .clicked()
                            {
                                self.locale_custom_mode = true;
                                self.locale_draft = current_locale.to_string();
                                ui.close();
                            }
                        });
                    ui.label(
                        RichText::new("修改地区后需要重启应用才能完全生效")
                            .size(12.0)
                            .color(pal.danger),
                    );
                });
            });

            if self.locale_custom_mode {
                setting_row(ui, pal, "自定义标签", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let resp = ant_text_input(
                            ui,
                            pal,
                            &mut self.locale_draft,
                            "例如 zh-Hant-HK",
                            180.0,
                        );
                        let enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ant_button(ui, pal, "保存", BtnKind::Primary, BtnSize::Middle, None)
                            .clicked()
                            || enter
                        {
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
                });
            }

            tips_box(
                ui,
                pal,
                &[
                    "作用于应用内打开的所有网页（含「前往官网」及其弹出的窗口），决定 Accept-Language 与页面区域，影响显示的语言与价格币种。",
                    "选「自定义」后可填任意 BCP 47 标签；Accept-Language 保存后立即生效。",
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
            settings_card_header(ui, pal, &t("settings.importTitle"), |_| {});

            setting_row(ui, pal, "并发数", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.import_concurrency.clamp(1, 100);
                    let r = ant_input_number_addon(
                        ui,
                        pal,
                        egui::DragValue::new(&mut v).range(1..=100).speed(1.0),
                        176.0,
                        None,
                        None,
                    );
                    if r.changed() || r.lost_focus() {
                        let clamped = v.clamp(1, 100);
                        if clamped != s.import_concurrency {
                            self.save_patch(json!({ "importConcurrency": clamped }), shared);
                        }
                    }
                    ui.label(
                        RichText::new("同时验证的账号数量，过大可能导致 API 限流")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            tips_box(
                ui,
                pal,
                &[
                    "建议范围 10-100。设置过大可能导致大量「验证失败」，设置过小则导入速度较慢。",
                    "导入几千条时会按这个并发分批校验，不会一次性发起全部请求。",
                    "与「账号刷新」里的批量并发相互独立，互不影响。",
                ],
            );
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
            settings_card_header(ui, pal, &t("settings.trayTitle"), |_| {});

            setting_row(ui, pal, "启用系统托盘", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.tray_enabled;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "trayEnabled": v }), shared);
                    }
                    ui.label(
                        RichText::new("在系统托盘显示图标")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "关闭按钮行为", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_enabled_ui(s.tray_enabled, |ui| {
                        let label = match s.close_action.as_str() {
                            "ask" => "每次询问",
                            "quit" => "退出程序",
                            _ => "最小化到托盘",
                        };
                        let close_resp = ant_select_btn(
                            ui,
                            pal,
                            label,
                            Some(168.0),
                            BtnSize::Middle,
                            None,
                            false,
                        );
                        egui::Popup::menu(&close_resp)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(168.0);
                                for (val, lbl) in [
                                    ("ask", "每次询问"),
                                    ("minimize", "最小化到托盘"),
                                    ("quit", "退出程序"),
                                ] {
                                    if ui.selectable_label(s.close_action == val, lbl).clicked() {
                                        self.save_patch(json!({ "closeAction": val }), shared);
                                        ui.close();
                                    }
                                }
                            });
                    });
                    ui.label(
                        RichText::new("点击关闭按钮时的行为")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            tips_box(
                ui,
                pal,
                &[
                    "双击托盘图标可以显示主窗口",
                    "右键托盘图标可以显示菜单",
                    "托盘菜单可以查看当前账户信息和用量",
                ],
            );
        });
    }

    fn show_data_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let data_dir = get_data_dir();
        let data_dir_str = data_dir.to_string_lossy().into_owned();

        section_card(ui, pal, |ui| {
            settings_card_header(ui, pal, &t("settings.dataTitle"), |_| {});

            setting_row(ui, pal, "数据目录", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(&data_dir_str)
                            .monospace()
                            .size(12.5)
                            .color(pal.text_primary),
                    );
                    if ant_button(ui, pal, "复制路径", BtnKind::Link, BtnSize::Small, None)
                        .clicked()
                    {
                        match copy_to_clipboard(&data_dir_str) {
                            Ok(()) => toast("success", "路径已复制"),
                            Err(e) => toast("error", e),
                        }
                    }
                    if ant_button(
                        ui,
                        pal,
                        "打开所在目录",
                        BtnKind::Link,
                        BtnSize::Small,
                        Some(Icon::Folder),
                    )
                    .clicked()
                    {
                        let _ = std::fs::create_dir_all(&data_dir);
                        if let Err(e) = open::that_detached(&data_dir) {
                            toast("error", format!("打开目录失败：{e}"));
                        }
                    }
                });
            });

            setting_row(ui, pal, "导入导出", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_enabled_ui(!self.exporting, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            if self.exporting { "导出中…" } else { "导出数据" },
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::ExternalLink),
                        )
                        .clicked()
                        {
                            self.exporting = true;
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = match tokio::task::spawn_blocking(build_backup_result)
                                    .await
                                    .map_err(|e| e.to_string())
                                    .and_then(|r| r)
                                {
                                    Ok(content) => {
                                        let filename = format!(
                                            "kiro-manager-lite-backup-{}.json",
                                            export_stamp()
                                        );
                                        export_to_file(&content, &filename).await.map(|v| {
                                            v.get("saved")
                                                .and_then(|b| b.as_bool())
                                                .unwrap_or(false)
                                        })
                                    }
                                    Err(e) => Err(e),
                                };
                                let _ = tx.send(SettingsMsg::ExportDone(res));
                                repaint();
                            });
                        }
                    });

                    ui.add_enabled_ui(!self.importing, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            if self.importing { "读取中…" } else { "导入数据" },
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Download),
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
                                let res = match tokio::fs::read(&path).await {
                                    Ok(bytes) => match parse_backup_bytes(&bytes) {
                                        Ok(file) => {
                                            let sum = summarize_backup(&file)
                                                .into_data_backup_summary(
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
                    });

                    ui.add_enabled_ui(!self.resetting, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            if self.resetting { "初始化中…" } else { "初始化" },
                            BtnKind::Danger,
                            BtnSize::Middle,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.reset_confirm_open = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("注意：「导出数据」生成的手动备份为明文 JSON，包含账号凭证与 API Key，请妥善保管。")
                        .size(12.0)
                        .color(pal.warning),
                );
            });

            tips_box(
                ui,
                pal,
                &[
                    "导出内容：账号、Kiro API Key、账号与 API Key 的用量记录、本地反代的 API Key。设置项、反代监听配置等不在其中。",
                    "导出为明文 .json 文件，包含账号凭证与各类 API Key，请妥善保管，不要发给他人。",
                    "导入只接受本应用导出的 .json 文件，替换本机对应的账号、API Key、用量记录与反代 API Key，其余数据保持不变；完成后应用自动重启。",
                    "初始化会先还原本应用改过的外部配置（机器码、Kiro IDE 端点、自动同意 AI 操作、已写入的桌面 agent），再清掉全部数据、日志、历史记录和备份目录，和初次安装时一样，完成后应用自动重启。",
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
            settings_card_header(ui, pal, &t("settings.backupTitle"), |_| {});

            setting_row(ui, pal, "备份计划", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let mut v = s.backup_enabled;
                    if ant_switch(ui, pal, &mut v).changed() {
                        self.save_patch(json!({ "backupEnabled": v }), shared);
                        self.fetch_backup_status();
                    }
                    ui.label(
                        RichText::new("开启后按下面的周期静默备份（本机密钥加密），内容与「导出数据」一致")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "执行周期", |ui| {
                ui.add_enabled_ui(s.backup_enabled, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let cur_label = BACKUP_CYCLE_OPTIONS
                            .iter()
                            .find(|(v, _)| *v == cycle.cycle_type)
                            .map(|(_, l)| *l)
                            .unwrap_or("N分钟");

                        let mut next_cycle = cycle.clone();
                        let mut changed = false;

                        let cyc_resp = ant_select_btn(
                            ui,
                            pal,
                            cur_label,
                            Some(118.0),
                            BtnSize::Middle,
                            None,
                            false,
                        );
                        egui::Popup::menu(&cyc_resp)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(118.0);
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
                                        ui.close();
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
                            let r = ant_input_number_addon(
                                ui,
                                pal,
                                egui::DragValue::new(&mut next_cycle.n)
                                    .range(min_n..=max_n)
                                    .speed(1.0),
                                146.0,
                                None,
                                Some(unit),
                            );
                            if r.changed() || r.lost_focus() {
                                changed = true;
                            }
                        }

                        if ct == "week" {
                            let wd_lbl = WEEKDAY_LABELS
                                .get(next_cycle.weekday as usize)
                                .copied()
                                .unwrap_or("周一");
                            let wd_resp = ant_select_btn(
                                ui,
                                pal,
                                wd_lbl,
                                Some(96.0),
                                BtnSize::Middle,
                                None,
                               false,
                            );
                            egui::Popup::menu(&wd_resp)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(96.0);
                                    for (idx, lbl) in WEEKDAY_LABELS.iter().enumerate() {
                                        if ui
                                            .selectable_label(
                                                next_cycle.weekday == idx as i64,
                                                *lbl,
                                            )
                                            .clicked()
                                        {
                                            next_cycle.weekday = idx as i64;
                                            changed = true;
                                            ui.close();
                                        }
                                    }
                                });
                        }

                        if ct == "month" {
                            let md_lbl = format!("{} 号", next_cycle.day);
                            let md_resp = ant_select_btn(
                                ui,
                                pal,
                                &md_lbl,
                                Some(96.0),
                                BtnSize::Middle,
                                None,
                                false,
                            );
                            egui::Popup::menu(&md_resp)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(96.0);
                                    for d in 1..=31 {
                                        if ui
                                            .selectable_label(
                                                next_cycle.day == d,
                                                format!("{d} 号"),
                                            )
                                            .clicked()
                                        {
                                            next_cycle.day = d;
                                            changed = true;
                                            ui.close();
                                        }
                                    }
                                });
                        }

                        if matches!(ct, "day" | "nDays" | "week" | "month") {
                            let r = ant_input_number_addon(
                                ui,
                                pal,
                                egui::DragValue::new(&mut next_cycle.hour)
                                    .range(0..=23)
                                    .speed(0.2),
                                126.0,
                                None,
                                Some("时"),
                            );
                            if r.changed() || r.lost_focus() {
                                changed = true;
                            }
                        }

                        if ct != "nMinutes" {
                            let r = ant_input_number_addon(
                                ui,
                                pal,
                                egui::DragValue::new(&mut next_cycle.minute)
                                    .range(0..=59)
                                    .speed(0.5),
                                126.0,
                                None,
                                Some("分"),
                            );
                            if r.changed() || r.lost_focus() {
                                changed = true;
                            }
                        }

                        if changed {
                            let normalized = normalize_backup_cycle(&next_cycle);
                            self.save_patch(json!({ "backupCycle": normalized }), shared);
                            self.fetch_backup_status();
                        }
                    });
                });
                ui.add_space(6.0);
                let desc = describe_backup_cycle(&cycle);
                let next_text =
                    match (s.backup_enabled, self.backup_state.as_ref().and_then(|b| b.next_at)) {
                        (true, Some(ts)) => format!(" · 下次执行 {}", format_checked_at(Some(ts))),
                        _ => String::new(),
                    };
                ui.label(
                    RichText::new(format!("{desc}{next_text}"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });

            setting_row(ui, pal, "保留份数", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_enabled_ui(s.backup_enabled, |ui| {
                        let mut keep = normalize_backup_keep(s.backup_keep);
                        let r = ant_input_number_addon(
                            ui,
                            pal,
                            egui::DragValue::new(&mut keep)
                                .range(BACKUP_KEEP_MIN..=BACKUP_KEEP_MAX)
                                .speed(0.5),
                            180.0,
                            Some("最新"),
                            Some("份"),
                        );
                        if r.changed() || r.lost_focus() {
                            let norm = normalize_backup_keep(keep);
                            if norm != s.backup_keep {
                                self.save_patch(json!({ "backupKeep": norm }), shared);
                            }
                        }
                    });
                    ui.label(
                        RichText::new("超出的旧备份在下次备份后自动删除")
                            .size(13.0)
                            .color(pal.text_muted),
                    );
                });
            });

            setting_row(ui, pal, "备份目录", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(&backup_dir_str)
                            .monospace()
                            .size(12.5)
                            .color(pal.text_primary),
                    );
                    if ant_button(ui, pal, "复制路径", BtnKind::Link, BtnSize::Small, None)
                        .clicked()
                    {
                        match copy_to_clipboard(&backup_dir_str) {
                            Ok(()) => toast("success", "路径已复制"),
                            Err(e) => toast("error", e),
                        }
                    }
                    if ant_button(
                        ui,
                        pal,
                        "打开所在目录",
                        BtnKind::Link,
                        BtnSize::Small,
                        Some(Icon::Folder),
                    )
                    .clicked()
                    {
                        let _ = crate::utils::ensure_private_dir(&backup_dir);
                        if let Err(e) = open::that_detached(&backup_dir) {
                            toast("error", format!("打开备份目录失败：{e}"));
                        }
                    }
                });
                ui.add_space(6.0);
                let last_str = match &self.backup_state {
                    Some(st) if st.last_at.is_some() => format!(
                        "上次备份：{} · 现有 {} 份{}",
                        format_checked_at(st.last_at),
                        st.count,
                        st.last_error
                            .as_deref()
                            .map(|e| format!("（{e}）"))
                            .unwrap_or_default()
                    ),
                    Some(st) => format!("上次备份：还没有备份过 · 现有 {} 份", st.count),
                    None => "正在读取备份状态…".to_string(),
                };
                ui.label(RichText::new(last_str).size(12.0).color(pal.text_muted));
            });

            setting_row(ui, pal, "", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_enabled_ui(!self.backing_up, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            if self.backing_up { "备份中…" } else { "立即备份" },
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::ExternalLink),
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
                    if ant_button(
                        ui,
                        pal,
                        "打开备份目录",
                        BtnKind::Default,
                        BtnSize::Middle,
                        Some(Icon::Folder),
                    )
                    .clicked()
                    {
                        let _ = crate::utils::ensure_private_dir(&backup_dir);
                        if let Err(e) = open::that_detached(&backup_dir) {
                            toast("error", format!("打开备份目录失败：{e}"));
                        }
                    }
                });
            });

            setting_row(ui, pal, "恢复密钥", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_enabled_ui(!self.key_busy, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "导出恢复密钥",
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::ExternalLink),
                        )
                        .clicked()
                        {
                            self.key_busy = true;
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = spawn_blocking(|| {
                                    let Some(path) = rfd::FileDialog::new()
                                        .set_title("导出恢复密钥")
                                        .set_file_name("kiro-manager-lite-recovery.key")
                                        .add_filter("恢复密钥", &["key"])
                                        .add_filter("全部文件", &["*"])
                                        .save_file()
                                    else {
                                        return Ok(false);
                                    };
                                    export_local_key_to_path(&path)?;
                                    Ok(true)
                                })
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r);
                                let _ = tx.send(SettingsMsg::KeyExported(res));
                                repaint();
                            });
                        }
                        if ant_button(
                            ui,
                            pal,
                            "导入恢复密钥",
                            BtnKind::Default,
                            BtnSize::Middle,
                            Some(Icon::Download),
                        )
                        .clicked()
                        {
                            self.key_busy = true;
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = spawn_blocking(|| {
                                    let Some(path) = rfd::FileDialog::new()
                                        .set_title("导入恢复密钥")
                                        .add_filter("恢复密钥", &["key"])
                                        .add_filter("全部文件", &["*"])
                                        .pick_file()
                                    else {
                                        return Ok(false);
                                    };
                                    import_local_key_from_path(&path)?;
                                    Ok(true)
                                })
                                .await
                                .map_err(|e| e.to_string())
                                .and_then(|r| r);
                                let _ = tx.send(SettingsMsg::KeyImported(res));
                                repaint();
                            });
                        }
                        if has_pre_rust_backup()
                            && ant_button(
                                ui,
                                pal,
                                "清理旧版迁移快照",
                                BtnKind::Link,
                                BtnSize::Small,
                                Some(Icon::Trash),
                            )
                            .clicked()
                        {
                            self.key_busy = true;
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = spawn_blocking(remove_pre_rust_backup)
                                    .await
                                    .map_err(|e| e.to_string())
                                    .and_then(|r| r);
                                let _ = tx.send(SettingsMsg::PreRustCleaned(res));
                                repaint();
                            });
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "用于跨设备迁移或重装后解密自动备份与加密主库（导出文件权限 0600），请与备份文件分开保存。",
                    )
                    .size(12.0)
                    .color(pal.text_muted),
                );
            });

            tips_box(
                ui,
                pal,
                &[
                    "自动备份文件已使用本机密钥加密保存（.json 扩展名），可在「导入数据」中直接恢复。",
                    "请务必将恢复密钥与备份文件分开存放（例如离线密码库或不同介质），切勿打包存放在同一处。",
                    "应用没开或电脑睡眠时错过的备份，下次启动或唤醒后补一次，不按错过的次数重复补。",
                ],
            );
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
                "导入数据",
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
                    ui.add_space(4.0);
                    ui.label(format!(
                        "包含：{}",
                        if parts.is_empty() {
                            "无可导入的内容".to_string()
                        } else {
                            parts.join("、")
                        }
                    ));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "文件里带了的部分会替换本机对应的数据，没带的部分和设置等其他数据保持不变；完成后应用自动重启。",
                        )
                        .size(12.5)
                        .color(pal.text_muted),
                    );
                    if sum.newer_schema {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "该文件来自更新版本的应用，本版本认识的部分会照常导入，其余部分会被忽略。",
                            )
                            .size(12.0)
                            .color(pal.warning),
                        );
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if solid_danger_button(
                                ui,
                                pal,
                                "导入并重启",
                                BtnSize::Middle,
                                None,
                                !self.importing,
                            )
                            .clicked()
                            {
                                do_apply = true;
                            }
                            ui.add_enabled_ui(!self.importing, |ui| {
                                if ant_button(
                                    ui,
                                    pal,
                                    "取消",
                                    BtnKind::Default,
                                    BtnSize::Middle,
                                    None,
                                )
                                .clicked()
                                {
                                    cancel = true;
                                }
                            });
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
            "初始化",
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
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(
                            ui,
                            pal,
                            if self.resetting {
                                "正在初始化…"
                            } else {
                                "确认初始化"
                            },
                            BtnSize::Middle,
                            None,
                            !self.resetting,
                        )
                        .clicked()
                        {
                            reset_go = true;
                        }
                        ui.add_enabled_ui(!self.resetting, |ui| {
                            if ant_button(
                                ui,
                                pal,
                                "取消",
                                BtnKind::Default,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                self.reset_confirm_open = false;
                            }
                        });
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

        self.show_cloud_modals(ctx, pal);
    }

    fn show_cloud_modals(&mut self, ctx: &egui::Context, pal: &ThemePalette) {
        let s = get_settings();

        // Cloud consent confirmation modal
        if let Some(pending) = self.cloud_confirm_pending.clone() {
            let preset = cloud_mode(&pending.origin);
            let is_direct = preset == "direct"
                || (preset == "custom"
                    && s.cloud_custom_modes
                        .get(&pending.origin)
                        .is_some_and(|m| m == "direct"));
            let mut open = true;
            let mut cancel_req = false;
            let mut ok_req = false;

            modal_window(
                ctx,
                "settings_cloud_confirm",
                &t("settings.cloudConfirmTitle"),
                540.0,
                &mut open,
                |ui| {
                    ui.label(RichText::new(t("settings.cloudScope")).size(13.5));
                    ui.add_space(10.0);
                    Frame::new()
                        .fill(pal.bg_block)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    strong(&pending.origin, 14.0)
                                        .monospace()
                                        .color(pal.text_primary),
                                );
                                let (ml, mt) = if is_direct {
                                    (t("settings.cloudDirect"), TagColor::Purple)
                                } else {
                                    (t("settings.cloudRelay"), TagColor::Processing)
                                };
                                ant_tag(ui, pal, &ml, mt);
                            });
                        });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(if is_direct {
                            t("settings.cloudDirectHint")
                        } else {
                            t("settings.cloudRelayHint")
                        })
                        .size(12.5)
                        .color(pal.text_muted),
                    );
                    if let Some(ref err) = self.cloud_confirm_error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let ok_lbl = if self.cloud_confirm_saving {
                                t("settings.cloudTesting")
                            } else {
                                t("settings.cloudAcknowledge")
                            };
                            if solid_danger_button(
                                ui,
                                pal,
                                &ok_lbl,
                                BtnSize::Middle,
                                None,
                                !self.cloud_confirm_saving,
                            )
                            .clicked()
                            {
                                ok_req = true;
                            }
                            ui.add_enabled_ui(!self.cloud_confirm_saving, |ui| {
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
                                    cancel_req = true;
                                }
                            });
                        });
                    });
                },
            );

            if (!open || cancel_req) && !self.cloud_confirm_saving {
                self.cloud_confirm_pending = None;
                self.cloud_confirm_error = None;
            } else if ok_req && !self.cloud_confirm_saving {
                self.cloud_confirm_saving = true;
                self.cloud_confirm_error = None;
                let tx = self.tx.clone();
                spawn(async move {
                    let test_res = test_cloud_connection(&pending.origin).await;
                    let res = if !test_res.ok {
                        let detail = test_res.error.unwrap_or_default();
                        Err(if detail.is_empty() {
                            t("settings.cloudFailed")
                        } else {
                            format!("{}: {detail}", t("settings.cloudFailed"))
                        })
                    } else {
                        let mode = test_res.mode.as_deref().unwrap_or("relay");
                        confirm_cloud(&pending, mode)
                    };
                    let _ = tx.send(SettingsMsg::CloudConfirmDone(res));
                    repaint();
                });
            }
        }

        // Custom Cloud URL Add / Edit / Delete modal
        if self.cloud_dialog_open {
            let deleting = matches!(self.cloud_dialog_mode, CloudDialogMode::Delete);
            let editing = matches!(self.cloud_dialog_mode, CloudDialogMode::Edit);
            let title = if deleting {
                t("settings.cloudDelete")
            } else if editing {
                t("settings.cloudEdit")
            } else {
                t("settings.cloudAdd")
            };

            let norm_origin = normalize_cloud_origin(&self.cloud_dialog_draft);
            let is_dup = norm_origin.as_ref().is_some_and(|o| {
                o != &self.cloud_dialog_original
                    && (CLOUD_PRESETS.iter().any(|(p, _)| *p == o.as_str())
                        || s.cloud_custom_urls.contains(o))
            });
            let input_err: Option<String> = if self.cloud_dialog_draft.is_empty() {
                None
            } else if norm_origin.is_none() {
                Some(t("settings.cloudInvalid"))
            } else if is_dup {
                Some(t("settings.cloudDuplicate"))
            } else {
                None
            };
            let can_submit = deleting
                || (norm_origin.is_some()
                    && norm_origin.as_deref() != Some(self.cloud_dialog_original.as_str())
                    && input_err.is_none());

            let mut open = self.cloud_dialog_open;
            let mut cancel_req = false;
            let mut save_req = false;

            modal_window(ctx, "settings_cloud_url_dialog", &title, 500.0, &mut open, |ui| {
                if deleting {
                    ui.label(t_fmt(
                        "settings.cloudDeleteConfirm",
                        &[("url", self.cloud_dialog_original.as_str())],
                    ));
                    if self.cloud_dialog_original == s.cloud_url {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t_fmt(
                                "settings.cloudDeleteActive",
                                &[("url", DEFAULT_CLOUD_URL)],
                            ))
                            .size(12.5)
                            .color(pal.warning),
                        );
                    }
                    if let Some(ref err) = self.cloud_dialog_error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).size(12.5).color(pal.danger));
                    }
                } else {
                    ui.label(strong(t("settings.cloudUrl"), 13.0));
                    ui.add_space(6.0);
                    let resp = ant_text_input(
                        ui,
                        pal,
                        &mut self.cloud_dialog_draft,
                        "https://relay.example.org",
                        440.0,
                    );
                    if resp.changed() {
                        self.cloud_dialog_error = None;
                    }
                    if resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && can_submit
                        && !self.cloud_dialog_saving
                    {
                        save_req = true;
                    }
                    ui.add_space(6.0);
                    if let Some(ref err) = input_err.as_ref().or(self.cloud_dialog_error.as_ref()) {
                        ui.label(RichText::new(*err).size(12.0).color(pal.danger));
                    } else {
                        ui.label(
                            RichText::new(if editing {
                                t("settings.cloudEditHint")
                            } else {
                                t("settings.cloudAddHint")
                            })
                            .size(12.0)
                            .color(pal.text_muted),
                        );
                    }
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if deleting {
                            if solid_danger_button(
                                ui,
                                pal,
                                &t("common.delete"),
                                BtnSize::Middle,
                                None,
                                !self.cloud_dialog_saving,
                            )
                            .clicked()
                            {
                                save_req = true;
                            }
                        } else {
                            let ok_lbl = if self.cloud_dialog_saving {
                                t("settings.cloudTesting")
                            } else {
                                t("common.save")
                            };
                            ui.add_enabled_ui(can_submit && !self.cloud_dialog_saving, |ui| {
                                if ant_button(
                                    ui,
                                    pal,
                                    &ok_lbl,
                                    BtnKind::Primary,
                                    BtnSize::Middle,
                                    None,
                                )
                                .clicked()
                                {
                                    save_req = true;
                                }
                            });
                        }
                        ui.add_enabled_ui(!self.cloud_dialog_saving, |ui| {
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
                                cancel_req = true;
                            }
                        });
                    });
                });
            });

            if (!open || cancel_req) && !self.cloud_dialog_saving {
                self.cloud_dialog_open = false;
                self.cloud_dialog_error = None;
            } else if save_req && !self.cloud_dialog_saving {
                if deleting {
                    let target = self.cloud_dialog_original.clone();
                    let updated = delete_custom_cloud_url(&target);
                    self.cloud_dialog_open = false;
                    let _ = self.tx.send(SettingsMsg::CloudUrlSaved {
                        action: "delete",
                        res: Ok((updated, "relay".to_string())),
                    });
                    repaint();
                } else if let Some(origin) = norm_origin {
                    self.cloud_dialog_saving = true;
                    self.cloud_dialog_error = None;
                    let replace = if editing {
                        Some(self.cloud_dialog_original.clone())
                    } else {
                        None
                    };
                    let tx = self.tx.clone();
                    spawn(async move {
                        let probe = probe_cloud_mode(&origin).await;
                        let res = if !probe.ok {
                            let detail = probe.error.unwrap_or_default();
                            Err(if detail.is_empty() {
                                t("settings.cloudFailed")
                            } else {
                                format!("{}: {detail}", t("settings.cloudFailed"))
                            })
                        } else {
                            let mode = probe.mode.unwrap_or_else(|| "relay".to_string());
                            upsert_custom_cloud_url(&origin, &mode, replace.as_deref())
                                .map(|updated| (updated, mode))
                        };
                        let _ = tx.send(SettingsMsg::CloudUrlSaved {
                            action: if replace.is_some() { "edit" } else { "add" },
                            res,
                        });
                        repaint();
                    });
                }
            }
        }
    }
}

fn settings_card_header(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    title: &str,
    extra: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.label(strong(title, 15.0).color(pal.text_primary));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            extra(ui);
        });
    });
    ui.add_space(6.0);
    subtle_divider(ui, pal);
    ui.add_space(12.0);
}

fn subtle_divider(ui: &mut egui::Ui, pal: &ThemePalette) {
    let avail = ui.available_width().max(20.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(avail, 1.0), Sense::hover());
    ui.painter().line_segment(
        [r.left_center(), r.right_center()],
        Stroke::new(1.0, pal.border_secondary),
    );
}

fn small_icon_btn(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    icon: Icon,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(4), pal.fill_hover);
        }
        let col = if resp.hovered() {
            pal.primary
        } else {
            pal.text_muted
        };
        paint_icon(
            ui.painter(),
            Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
            icon,
            col,
        );
    }
    resp.on_hover_text(tooltip)
}

fn setting_row(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let label_w = if matches!(current_language(), "zh-CN" | "zh-TW" | "ja") {
        130.0
    } else {
        200.0
    };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let (lbl_rect, _) = ui.allocate_exact_size(Vec2::new(label_w, 26.0), Sense::hover());
        if !label.is_empty() {
            let text = format!("{label}:");
            ui.painter().text(
                pos2(lbl_rect.max.x, lbl_rect.center().y),
                Align2::RIGHT_CENTER,
                text,
                FontId::proportional(13.5),
                pal.text_primary,
            );
        }
        ui.vertical(|ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
    });
    ui.add_space(12.0);
}

fn choice_card(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    selected: bool,
    label: &str,
    draw_graphic: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(76.0, 72.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let border = if selected {
            pal.primary
        } else if resp.hovered() {
            pal.primary_border
        } else {
            pal.border_control
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            Color32::TRANSPARENT,
            Stroke::new(1.5, border),
            egui::StrokeKind::Inside,
        );

        if selected {
            ui.painter()
                .circle_filled(pos2(rect.max.x - 10.0, rect.min.y + 10.0), 4.0, pal.primary);
        }

        let fg = if selected {
            pal.primary
        } else {
            pal.text_primary
        };
        let graphic_rect = Rect::from_center_size(
            pos2(rect.center().x, rect.min.y + 25.0),
            Vec2::new(34.0, 24.0),
        );
        draw_graphic(ui.painter(), graphic_rect, fg);

        let font = if selected {
            FontId::new(13.0, egui::FontFamily::Name("bold".into()))
        } else {
            FontId::proportional(13.0)
        };
        ui.painter().text(
            pos2(rect.center().x, rect.max.y - 16.0),
            Align2::CENTER_CENTER,
            label,
            font,
            fg,
        );
    }
    resp
}

fn draw_theme_mode_icon(
    painter: &egui::Painter,
    center: Pos2,
    mode: &str,
    color: Color32,
    bg_card: Color32,
) {
    let stroke = Stroke::new(1.6, color);
    match mode {
        "auto" => {
            let monitor = Rect::from_center_size(center + vec2(0.0, -2.5), vec2(18.0, 12.5));
            painter.rect_stroke(monitor, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    pos2(center.x, monitor.max.y),
                    pos2(center.x, monitor.max.y + 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(center.x - 3.5, monitor.max.y + 4.0),
                    pos2(center.x + 3.5, monitor.max.y + 4.0),
                ],
                stroke,
            );
            let sc = monitor.center();
            painter.circle_filled(sc, 2.0, color);
            for k in 0..8 {
                let a = (k as f32) * std::f32::consts::FRAC_PI_4;
                painter.line_segment(
                    [
                        sc + vec2(a.cos(), a.sin()) * 3.0,
                        sc + vec2(a.cos(), a.sin()) * 4.0,
                    ],
                    Stroke::new(1.1, color),
                );
            }
        }
        "light" => {
            painter.circle_filled(center, 4.0, color);
            for k in 0..8 {
                let a = (k as f32) * std::f32::consts::FRAC_PI_4;
                painter.line_segment(
                    [
                        center + vec2(a.cos(), a.sin()) * 6.5,
                        center + vec2(a.cos(), a.sin()) * 9.0,
                    ],
                    stroke,
                );
            }
        }
        _ => {
            // dark crescent moon + star
            painter.circle_filled(center + vec2(-0.5, 0.5), 7.5, color);
            painter.circle_filled(center + vec2(3.2, -2.2), 6.0, bg_card);
            let star = center + vec2(5.2, -5.5);
            painter.line_segment(
                [star + vec2(-2.0, 0.0), star + vec2(2.0, 0.0)],
                Stroke::new(1.4, color),
            );
            painter.line_segment(
                [star + vec2(0.0, -2.0), star + vec2(0.0, 2.0)],
                Stroke::new(1.4, color),
            );
        }
    }
}

fn draw_layout_mode_icon(painter: &egui::Painter, center: Pos2, mode: &str, color: Color32) {
    let outer = Rect::from_center_size(center, vec2(20.0, 17.0));
    painter.rect_stroke(
        outer,
        CornerRadius::same(2),
        Stroke::new(1.6, color),
        egui::StrokeKind::Inside,
    );
    let shade = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 88);
    if mode == "side" {
        let div_x = outer.min.x + 6.5;
        painter.line_segment(
            [pos2(div_x, outer.min.y), pos2(div_x, outer.max.y)],
            Stroke::new(1.4, color),
        );
        let fill_r = Rect::from_min_max(
            outer.min + vec2(1.5, 1.5),
            pos2(div_x - 1.0, outer.max.y - 1.5),
        );
        painter.rect_filled(fill_r, CornerRadius::same(1), shade);
    } else {
        let div_y = outer.min.y + 5.5;
        painter.line_segment(
            [pos2(outer.min.x, div_y), pos2(outer.max.x, div_y)],
            Stroke::new(1.4, color),
        );
        let fill_r = Rect::from_min_max(
            outer.min + vec2(1.5, 1.5),
            pos2(outer.max.x - 1.5, div_y - 1.0),
        );
        painter.rect_filled(fill_r, CornerRadius::same(1), shade);
    }
}

fn ant_radio(ui: &mut egui::Ui, pal: &ThemePalette, selected: bool, label: &str) -> egui::Response {
    let font = FontId::proportional(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, pal.text_primary);
    let w = 16.0 + 8.0 + galley.size().x;
    let h = 24.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let cc = pos2(rect.min.x + 8.0, rect.center().y);
        if selected {
            ui.painter()
                .circle_stroke(cc, 7.5, Stroke::new(1.5, pal.primary));
            ui.painter().circle_filled(cc, 4.0, pal.primary);
        } else {
            let bcol = if resp.hovered() {
                pal.primary
            } else {
                pal.border_control
            };
            ui.painter().circle_filled(cc, 7.5, pal.bg_card);
            ui.painter().circle_stroke(cc, 7.5, Stroke::new(1.0, bcol));
        }
        ui.painter().galley(
            pos2(rect.min.x + 24.0, rect.center().y - galley.size().y * 0.5),
            galley,
            pal.text_primary,
        );
    }
    resp
}

fn ant_text_input(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    text: &mut String,
    hint: &str,
    width: f32,
) -> egui::Response {
    Frame::new()
        .fill(pal.bg_input)
        .stroke(Stroke::new(1.0, pal.border_control))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(width - 20.0, 22.0));
            ui.set_max_size(Vec2::new(width - 20.0, 22.0));
            ui.spacing_mut().interact_size.y = 22.0;
            ui.centered_and_justified(|ui| {
                ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(hint)
                        .frame(Frame::NONE)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(width - 20.0),
                )
            })
            .inner
        })
        .inner
}

fn ant_input_number_addon(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    drag: egui::DragValue<'_>,
    total_width: f32,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> egui::Response {
    let prefix_w = prefix.map_or(0.0, |p| (p.chars().count() as f32 * 13.0 + 18.0).max(38.0));
    let suffix_w = suffix.map_or(0.0, |s| (s.chars().count() as f32 * 13.0 + 18.0).max(38.0));
    let mid_w = (total_width - prefix_w - suffix_w).max(52.0);
    let h = 30.0;

    let frame_resp = Frame::new()
        .fill(pal.bg_input)
        .stroke(Stroke::new(1.0, pal.border_control))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if let Some(pre) = prefix {
                    let (pr, _) = ui.allocate_exact_size(Vec2::new(prefix_w, h), Sense::hover());
                    ui.painter().rect_filled(
                        pr,
                        CornerRadius {
                            nw: 6,
                            sw: 6,
                            ne: 0,
                            se: 0,
                        },
                        pal.bg_block,
                    );
                    ui.painter().line_segment(
                        [pr.right_top(), pr.right_bottom()],
                        Stroke::new(1.0, pal.border_control),
                    );
                    ui.painter().text(
                        pr.center(),
                        Align2::CENTER_CENTER,
                        pre,
                        FontId::proportional(13.0),
                        pal.text_secondary,
                    );
                }

                let inner = ui
                    .allocate_ui(Vec2::new(mid_w, h), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                            ui.visuals_mut().widgets.hovered.bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
                            ui.visuals_mut().widgets.active.bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.active.weak_bg_fill = Color32::TRANSPARENT;
                            ui.visuals_mut().widgets.active.bg_stroke = Stroke::NONE;
                            ui.add_sized([mid_w - 8.0, h - 4.0], drag)
                        })
                        .inner
                    })
                    .inner;

                if let Some(suf) = suffix {
                    let (sr, _) = ui.allocate_exact_size(Vec2::new(suffix_w, h), Sense::hover());
                    ui.painter().rect_filled(
                        sr,
                        CornerRadius {
                            nw: 0,
                            sw: 0,
                            ne: 6,
                            se: 6,
                        },
                        pal.bg_block,
                    );
                    ui.painter().line_segment(
                        [sr.left_top(), sr.left_bottom()],
                        Stroke::new(1.0, pal.border_control),
                    );
                    ui.painter().text(
                        sr.center(),
                        Align2::CENTER_CENTER,
                        suf,
                        FontId::proportional(13.0),
                        pal.text_secondary,
                    );
                }

                inner
            })
            .inner
        });
    frame_resp.inner
}

fn tips_box(ui: &mut egui::Ui, pal: &ThemePalette, tips: &[&str]) {
    ui.add_space(4.0);
    Frame::new()
        .fill(pal.bg_block)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            for tip in tips {
                ui.label(
                    RichText::new(format!("• {tip}"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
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
    format!(
        "下次刷新 {}（{countdown}）",
        format_checked_at(Some(target))
    )
}

fn describe_backup_cycle(c: &BackupCycle) -> String {
    let time = format!("{:02}:{:02}", c.hour, c.minute);
    match c.cycle_type.as_str() {
        "day" => format!("每天 {time} 执行一次"),
        "nDays" => format!("每隔 {} 天的 {time} 执行一次", c.n),
        "hour" => format!("每小时的第 {} 分钟执行一次", c.minute),
        "nHours" => format!("每隔 {} 小时的第 {} 分钟执行一次", c.n, c.minute),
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
