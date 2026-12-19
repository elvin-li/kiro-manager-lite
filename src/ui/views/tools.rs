use crate::events::{repaint, toast, AppEvent};
use crate::export::{export_to_xlsx, reveal_exported};
use crate::i18n::{t, t_fmt};
use crate::kiro::machine_id::{
    get_machine_id_status, machine_id_location_file, reset_machine_id, restore_machine_id,
};
use crate::kiro::permissions::{
    disable_shell_auto_approve, enable_shell_auto_approve, get_shell_auto_approve_status,
    shell_approve_target_path,
};
use crate::net::outbound_log::{clear_outbound_domains, list_outbound_domains, list_outbound_events};
use crate::runtime::spawn;
use crate::store::{get_settings, set_settings};
use crate::tools::credits_calc::{
    calc_kiro_credits_with_rate, format_cny, format_credit, format_usd, left_text, utc_month_range,
    utc_text, DEFAULT_USD_CNY_RATE, FIRST_UPGRADE_DISCOUNT, KIRO_PLANS, RULES_EFFECTIVE_MS,
    TRIAL_CREDITS, TRIAL_VALID_MONTHS,
};
use crate::tools::network_check::{get_ip_info, test_site};
use crate::types::{
    IpInfo, MachineIdActionResult, MachineIdSnapshot, MachineIdStatus, OutboundDomainEntry,
    OutboundRequestEvent, ShellAutoApproveStatus, SiteTestResult, XlsxColumn, XlsxSheet,
    DEFAULT_AWS_SDK_VERSION, DEFAULT_KIRO_IDE_VERSION, KIRO_SDK_VERSIONS_JSON,
};
use crate::ui::helpers::{copy_to_clipboard, format_full_datetime};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::{UiAction, UiShared};
use crate::ui::widgets::{
    ant_button, ant_checkbox, ant_select_btn, ant_switch, ant_tag, modal_window, section_card,
    strong, BtnKind, BtnSize,
};
use crate::utils::now_ms;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike, Utc};
use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Sense,
    Shape, Stroke, Vec2,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const SITE_TARGETS: [(&str, &str, &str); 5] = [
    ("github", "GitHub", "github.com"),
    ("google", "Google", "google.com"),
    ("youtube", "YouTube", "youtube.com"),
    ("kiro", "Kiro", "kiro.dev"),
    ("amazon", "Amazon", "amazon.com"),
];

pub(crate) struct RetryStatusOption {
    pub status: u16,
    pub label: &'static str,
    pub desc: &'static str,
    pub recommended: bool,
}

pub(crate) const RETRYABLE_STATUS_OPTIONS: &[RetryStatusOption] = &[
    RetryStatusOption {
        status: 429,
        label: "请求过于频繁",
        desc: "Kiro 风控限流，就是「Too many requests」那个提示。等一会通常能恢复",
        recommended: true,
    },
    RetryStatusOption {
        status: 500,
        label: "服务端内部错误",
        desc: "Kiro 后端处理失败，属于偶发故障，重试通常能过",
        recommended: true,
    },
    RetryStatusOption {
        status: 502,
        label: "网关错误",
        desc: "Kiro 上游网关异常，一般是瞬时的",
        recommended: true,
    },
    RetryStatusOption {
        status: 503,
        label: "服务暂时不可用",
        desc: "后端高负载或临时容量不足，与账号额度无关",
        recommended: true,
    },
    RetryStatusOption {
        status: 504,
        label: "网关超时",
        desc: "上游处理超时，重试有机会成功",
        recommended: true,
    },
    RetryStatusOption {
        status: 408,
        label: "请求超时",
        desc: "服务端未在预期时间内收到完整请求，重试通常有效",
        recommended: true,
    },
    RetryStatusOption {
        status: 402,
        label: "额度已用尽",
        desc: "本周期请求次数用完。重试无效，要等额度重置；勾选后仅对非额度类原因生效",
        recommended: false,
    },
    RetryStatusOption {
        status: 403,
        label: "无权限 / 凭证失效",
        desc: "Key 失效、被封禁或无该模型权限。需要换 Key 或重新登录，重试基本无效",
        recommended: false,
    },
    RetryStatusOption {
        status: 409,
        label: "资源冲突",
        desc: "并发冲突或状态不匹配，少数情况下重试有效",
        recommended: false,
    },
];

pub(crate) const RECOMMENDED_RETRY_STATUSES: &[u16] = &[429, 500, 502, 503, 504, 408];

#[derive(Clone, Debug)]
struct KiroVersionPair {
    ide: String,
    sdks: Vec<String>,
}

fn compare_semver(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> Vec<u64> {
        s.split(['.', '-'])
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let pa = parse(a);
    let pb = parse(b);
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let la = pa.get(i).copied().unwrap_or(0);
        let lb = pb.get(i).copied().unwrap_or(0);
        if la != lb {
            return la.cmp(&lb);
        }
    }
    std::cmp::Ordering::Equal
}

fn kiro_version_pairs() -> &'static [KiroVersionPair] {
    static PAIRS: OnceLock<Vec<KiroVersionPair>> = OnceLock::new();
    PAIRS.get_or_init(|| {
        let Ok(root) = serde_json::from_str::<Value>(KIRO_SDK_VERSIONS_JSON) else {
            return Vec::new();
        };
        let Some(arr) = root.get("versions").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for item in arr {
            if item.get("status").and_then(|v| v.as_str()) != Some("ok") {
                continue;
            }
            let Some(ide) = item.get("ide").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(sdks_val) = item
                .get("packages")
                .and_then(|p| p.get("@aws/codewhisperer-streaming-client"))
                .and_then(|v| v.as_array())
            else {
                continue;
            };
            let mut sdks: Vec<String> = sdks_val
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect();
            if sdks.is_empty() {
                continue;
            }
            sdks.sort_by(|a, b| compare_semver(b, a));
            out.push(KiroVersionPair {
                ide: ide.to_string(),
                sdks,
            });
        }
        out.sort_by(|a, b| compare_semver(&b.ide, &a.ide));
        out
    })
}

enum ToolsMsg {
    ShellStatus {
        res: Result<ShellAutoApproveStatus, String>,
        notify: bool,
    },
    ShellToggled {
        res: Result<ShellAutoApproveStatus, String>,
        enabled: bool,
        had_backup: bool,
    },
    MachineStatus {
        status: MachineIdStatus,
        notify: bool,
    },
    MachineAction {
        res: Result<MachineIdActionResult, String>,
        done_label: &'static str,
    },
    IpLoaded(Result<IpInfo, String>),
    SiteTested(String, SiteTestResult),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolPage {
    AutoApprove,
    MachineId,
    KiroVersion,
    OutboundDomains,
    NetworkCheck,
    KiroCredits,
}

impl ToolPage {
    const ALL: [Self; 6] = [
        Self::AutoApprove,
        Self::MachineId,
        Self::KiroVersion,
        Self::OutboundDomains,
        Self::NetworkCheck,
        Self::KiroCredits,
    ];

    fn title(self) -> String {
        match self {
            Self::AutoApprove => t("tools.autoApproveTitle"),
            Self::MachineId => t("tools.machineIdTitle"),
            Self::KiroVersion => t("tools.kiroVersionTitle"),
            Self::OutboundDomains => t("tools.outboundTitle"),
            Self::NetworkCheck => t("tools.networkTitle"),
            Self::KiroCredits => t("tools.creditsTitle"),
        }
    }

    fn desc(self) -> String {
        match self {
            Self::AutoApprove => t("tools.autoApproveDesc"),
            Self::MachineId => t("tools.machineIdDesc"),
            Self::KiroVersion => t("tools.kiroVersionDesc"),
            Self::OutboundDomains => t("tools.outboundDesc"),
            Self::NetworkCheck => t("tools.networkDesc"),
            Self::KiroCredits => t("tools.creditsDesc"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::AutoApprove => Icon::Zap,
            Self::MachineId => Icon::Sliders,
            Self::KiroVersion => Icon::Shield,
            Self::OutboundDomains => Icon::Globe,
            Self::NetworkCheck => Icon::Activity,
            Self::KiroCredits => Icon::BarChart,
        }
    }

    fn accent(self) -> Color32 {
        match self {
            Self::AutoApprove => Color32::from_rgb(0xfa, 0x8c, 0x16),
            Self::MachineId => Color32::from_rgb(0x16, 0x77, 0xff),
            Self::KiroVersion => Color32::from_rgb(0x72, 0x2e, 0xd1),
            Self::OutboundDomains => Color32::from_rgb(0x13, 0xc2, 0xc2),
            Self::NetworkCheck => Color32::from_rgb(0x52, 0xc4, 0x1a),
            Self::KiroCredits => Color32::from_rgb(0xeb, 0x2f, 0x96),
        }
    }
}

const CREDITS_SOURCES: [(&str, &str); 2] = [
    ("tools.creditsSourceBilling", "https://kiro.dev/docs/billing/"),
    (
        "tools.creditsSourceTrial",
        "https://kiro.dev/blog/kiros-new-free-trial-gives-you-500-extra-credits/",
    ),
];

pub struct ToolsViewState {
    active_tool: Option<ToolPage>,
    shell_init: bool,
    machine_init: bool,
    network_init: bool,
    tx: Sender<ToolsMsg>,
    rx: Receiver<ToolsMsg>,

    // Shell auto-approve
    shell_status: Option<ShellAutoApproveStatus>,
    shell_loading: bool,
    shell_busy: bool,
    shell_confirm_open: bool,

    // Machine ID
    machine_status: Option<MachineIdStatus>,
    machine_loading: bool,
    machine_busy: Option<&'static str>,
    machine_reset_confirm_open: bool,
    machine_restore_confirm_open: bool,

    // Kiro version
    ver_editing: bool,
    ver_draft_ide: String,
    ver_draft_sdk: String,
    ver_confirm_open: bool,
    ver_acknowledged: bool,
    ver_reset_open: bool,

    // Outbound domains
    outbound_domains: Vec<OutboundDomainEntry>,
    outbound_last_poll: Instant,
    outbound_detail_open: bool,
    outbound_detail_host: Option<String>,
    outbound_events: Vec<OutboundRequestEvent>,

    // Network check
    ip_info: Option<IpInfo>,
    ip_error: Option<String>,
    ip_loading: bool,
    site_results: HashMap<String, SiteTestResult>,
    site_testing: HashMap<String, bool>,

    // Credits calculator
    credits_mode_custom: bool,
    credits_first_upgrade: bool,
    credits_currency_cny: bool,
    credits_cny_rate: f64,
    credits_cny_rate_draft: String,
    credits_rate_modal_open: bool,
    credits_selected_plan: usize,
    credits_custom_year: i32,
    credits_custom_month: u32,
    credits_custom_day: u32,
    credits_custom_hour: u32,
    credits_custom_min: u32,
    credits_custom_sec: u32,
    credits_custom_ts_input: String,
}

impl Default for ToolsViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let settings = get_settings();
        let init_ms = now_ms().max(RULES_EFFECTIVE_MS);
        let init_dt: DateTime<Utc> = Utc
            .timestamp_millis_opt(init_ms)
            .single()
            .unwrap_or_else(Utc::now);
        Self {
            active_tool: None,
            shell_init: false,
            machine_init: false,
            network_init: false,
            tx,
            rx,
            shell_status: None,
            shell_loading: false,
            shell_busy: false,
            shell_confirm_open: false,
            machine_status: None,
            machine_loading: false,
            machine_busy: None,
            machine_reset_confirm_open: false,
            machine_restore_confirm_open: false,
            ver_editing: false,
            ver_draft_ide: settings.kiro_ide_version,
            ver_draft_sdk: settings.aws_sdk_version,
            ver_confirm_open: false,
            ver_acknowledged: false,
            ver_reset_open: false,
            outbound_domains: Vec::new(),
            outbound_last_poll: Instant::now() - Duration::from_secs(10),
            outbound_detail_open: false,
            outbound_detail_host: None,
            outbound_events: Vec::new(),
            ip_info: None,
            ip_error: None,
            ip_loading: false,
            site_results: HashMap::new(),
            site_testing: HashMap::new(),
            credits_mode_custom: false,
            credits_first_upgrade: true,
            credits_currency_cny: false,
            credits_cny_rate: DEFAULT_USD_CNY_RATE,
            credits_cny_rate_draft: format!("{DEFAULT_USD_CNY_RATE}"),
            credits_rate_modal_open: false,
            credits_selected_plan: 1,
            credits_custom_year: init_dt.year(),
            credits_custom_month: init_dt.month(),
            credits_custom_day: init_dt.day(),
            credits_custom_hour: init_dt.hour(),
            credits_custom_min: init_dt.minute(),
            credits_custom_sec: init_dt.second(),
            credits_custom_ts_input: utc_text(init_ms),
        }
    }
}

impl ToolsViewState {
    pub fn on_event(&mut self, _event: &AppEvent) {}

    fn ensure_tool_init(&mut self, page: ToolPage) {
        match page {
            ToolPage::AutoApprove if !self.shell_init => {
                self.shell_init = true;
                self.refresh_shell(false);
            }
            ToolPage::MachineId if !self.machine_init => {
                self.machine_init = true;
                self.refresh_machine_id(false);
            }
            ToolPage::OutboundDomains => {
                if self.outbound_last_poll.elapsed() >= Duration::from_secs(2) {
                    self.refresh_outbound();
                }
            }
            ToolPage::NetworkCheck if !self.network_init => {
                self.network_init = true;
                self.refresh_network_all();
            }
            _ => {}
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                ToolsMsg::ShellStatus { res, notify } => {
                    self.shell_loading = false;
                    match res {
                        Ok(s) => {
                            self.shell_status = Some(s);
                            if notify {
                                toast("success", t("tools.autoApproveRechecked"));
                            }
                        }
                        Err(e) => toast("error", e),
                    }
                }
                ToolsMsg::ShellToggled {
                    res,
                    enabled,
                    had_backup,
                } => {
                    self.shell_busy = false;
                    match res {
                        Ok(s) => {
                            self.shell_status = Some(s);
                            self.shell_confirm_open = false;
                            if enabled {
                                toast("success", t("tools.autoApproveEnabled"));
                            } else if had_backup {
                                toast("success", t("tools.autoApproveDisabledRestored"));
                            } else {
                                toast("success", t("tools.autoApproveDisabledRemoved"));
                            }
                        }
                        Err(e) => toast(
                            "error",
                            format!(
                                "{}: {e}",
                                if enabled {
                                    t("tools.autoApproveEnableFailed")
                                } else {
                                    t("tools.autoApproveDisableFailed")
                                }
                            ),
                        ),
                    }
                }
                ToolsMsg::MachineStatus { status, notify } => {
                    self.machine_loading = false;
                    self.machine_status = Some(status);
                    if notify {
                        toast("success", t("tools.machineIdReread"));
                    }
                }
                ToolsMsg::MachineAction { res, done_label } => {
                    self.machine_busy = None;
                    match res {
                        Ok(action_res) => {
                            self.machine_status = Some(action_res.status);
                            let done_str = t(done_label);
                            let msg = if action_res.ide_closed {
                                if action_res.ide_restarted {
                                    t_fmt(
                                        "tools.machineIdIdeRestarted",
                                        &[("done", done_str.as_str())],
                                    )
                                } else {
                                    t_fmt(
                                        "tools.machineIdIdeClosed",
                                        &[("done", done_str.as_str())],
                                    )
                                }
                            } else {
                                t_fmt(
                                    "tools.machineIdIdeNextStart",
                                    &[("done", done_str.as_str())],
                                )
                            };
                            if action_res.warnings.is_empty() {
                                toast("success", msg);
                            } else {
                                let sep = t("tools.machineIdWarningSep");
                                let warnings = action_res.warnings.join(&sep);
                                toast(
                                    "warn",
                                    t_fmt(
                                        "tools.machineIdPartialWritten",
                                        &[("result", msg.as_str()), ("warnings", warnings.as_str())],
                                    ),
                                );
                            }
                        }
                        Err(e) => toast("error", e),
                    }
                }
                ToolsMsg::IpLoaded(res) => {
                    self.ip_loading = false;
                    match res {
                        Ok(info) => {
                            self.ip_info = Some(info);
                            self.ip_error = None;
                        }
                        Err(e) => {
                            self.ip_info = None;
                            self.ip_error = Some(e);
                        }
                    }
                }
                ToolsMsg::SiteTested(id, res) => {
                    self.site_testing.insert(id.clone(), false);
                    self.site_results.insert(id, res);
                }
            }
        }
    }

    fn refresh_shell(&mut self, notify: bool) {
        if self.shell_loading {
            return;
        }
        self.shell_loading = true;
        let tx = self.tx.clone();
        spawn(async move {
            let status = get_shell_auto_approve_status().await;
            let _ = tx.send(ToolsMsg::ShellStatus {
                res: Ok(status),
                notify,
            });
        });
    }

    fn enable_shell(&mut self) {
        if self.shell_busy {
            return;
        }
        self.shell_busy = true;
        let tx = self.tx.clone();
        spawn(async move {
            let res = enable_shell_auto_approve().await;
            let _ = tx.send(ToolsMsg::ShellToggled {
                res,
                enabled: true,
                had_backup: false,
            });
            repaint();
        });
    }

    fn disable_shell(&mut self) {
        if self.shell_busy {
            return;
        }
        let had_backup = self
            .shell_status
            .as_ref()
            .map(|s| s.has_backup)
            .unwrap_or(false);
        self.shell_busy = true;
        let tx = self.tx.clone();
        spawn(async move {
            let res = disable_shell_auto_approve().await;
            let _ = tx.send(ToolsMsg::ShellToggled {
                res,
                enabled: false,
                had_backup,
            });
            repaint();
        });
    }

    fn refresh_machine_id(&mut self, notify: bool) {
        if self.machine_loading {
            return;
        }
        self.machine_loading = true;
        let tx = self.tx.clone();
        spawn(async move {
            let status = get_machine_id_status().await;
            let _ = tx.send(ToolsMsg::MachineStatus { status, notify });
            repaint();
        });
    }

    fn do_reset_machine_id(&mut self) {
        if self.machine_busy.is_some() {
            return;
        }
        self.machine_busy = Some("reset");
        let tx = self.tx.clone();
        spawn(async move {
            let res = reset_machine_id().await;
            let _ = tx.send(ToolsMsg::MachineAction {
                res,
                done_label: "tools.machineIdResetDone",
            });
            repaint();
        });
    }

    fn do_restore_machine_id(&mut self) {
        if self.machine_busy.is_some() {
            return;
        }
        self.machine_busy = Some("restore");
        let tx = self.tx.clone();
        spawn(async move {
            let res = restore_machine_id().await;
            let _ = tx.send(ToolsMsg::MachineAction {
                res,
                done_label: "tools.machineIdRestoreDone",
            });
            repaint();
        });
    }

    fn refresh_outbound(&mut self) {
        let mut next = list_outbound_domains();
        next.sort_by_key(|d| d.first_at);
        self.outbound_domains = next;
        self.outbound_last_poll = Instant::now();
        if self.outbound_detail_open {
            self.outbound_events = list_outbound_events(self.outbound_detail_host.as_deref());
        }
    }

    fn refresh_ip(&mut self) {
        if self.ip_loading {
            return;
        }
        self.ip_loading = true;
        self.ip_error = None;
        let tx = self.tx.clone();
        spawn(async move {
            let res = get_ip_info().await;
            let _ = tx.send(ToolsMsg::IpLoaded(res));
            repaint();
        });
    }

    fn test_one_site(&mut self, id: &str) {
        if self.site_testing.get(id).copied().unwrap_or(false) {
            return;
        }
        self.site_testing.insert(id.to_string(), true);
        let id_owned = id.to_string();
        let tx = self.tx.clone();
        spawn(async move {
            let res = match test_site(&id_owned).await {
                Ok(r) => r,
                Err(e) => SiteTestResult {
                    id: id_owned.clone(),
                    url: String::new(),
                    ok: false,
                    status: None,
                    latency_ms: None,
                    error: Some(e),
                },
            };
            let _ = tx.send(ToolsMsg::SiteTested(id_owned, res));
            repaint();
        });
    }

    fn refresh_network_all(&mut self) {
        self.refresh_ip();
        for (id, _, _) in SITE_TARGETS {
            self.test_one_site(id);
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        self.drain_messages();

        let Some(page) = self.active_tool else {
            self.show_tool_grid(ui, shared);
            return;
        };

        self.ensure_tool_init(page);
        match page {
            ToolPage::OutboundDomains => {
                ui.ctx().request_repaint_after(Duration::from_secs(2));
            }
            ToolPage::KiroCredits if !self.credits_mode_custom => {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
            _ => {}
        }

        let pal = shared.palette;
        let back_clicked = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let back_label = format!("← {}", t("tools.backToTools"));
                let clicked = ant_button(
                    ui,
                    pal,
                    &back_label,
                    BtnKind::Default,
                    BtnSize::Middle,
                    None,
                )
                .clicked();
                let (sep_r, _) = ui.allocate_exact_size(Vec2::new(1.0, 18.0), Sense::hover());
                ui.painter().line_segment(
                    [sep_r.center_top(), sep_r.center_bottom()],
                    Stroke::new(1.0, pal.border),
                );
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint_icon(ui.painter(), ir, page.icon(), page.accent());
                ui.label(strong(page.title(), 16.0).color(pal.text_primary));
                clicked
            })
            .inner;

        if back_clicked {
            self.active_tool = None;
            return;
        }
        ui.add_space(14.0);

        match page {
            ToolPage::AutoApprove => {
                self.show_shell_auto_approve_card(ui, shared);
                self.show_shell_confirm_modal(ui.ctx(), shared);
            }
            ToolPage::MachineId => {
                self.show_machine_id_card(ui, shared);
                self.show_machine_confirm_modals(ui.ctx(), shared);
            }
            ToolPage::KiroVersion => {
                self.show_kiro_version_card(ui, shared);
                self.show_kiro_version_modals(ui.ctx(), shared);
            }
            ToolPage::OutboundDomains => {
                self.show_outbound_domains_card(ui, shared);
                self.show_outbound_detail_modal(ui.ctx(), shared);
            }
            ToolPage::NetworkCheck => {
                self.show_network_check_card(ui, shared);
            }
            ToolPage::KiroCredits => {
                self.show_credits_calc_card(ui, shared);
                self.show_credits_rate_modal(ui.ctx(), shared);
            }
        }
    }

    fn show_tool_grid(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let avail_w = ui.available_width().max(240.0);
        let cols = if avail_w >= 820.0 {
            3usize
        } else if avail_w >= 520.0 {
            2usize
        } else {
            1usize
        };
        let gap = 16.0;
        let tile_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(200.0);
        let tile_h = 156.0;
        let mut opened: Option<ToolPage> = None;

        for row in ToolPage::ALL.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &page in row {
                    let (rect, resp) =
                        ui.allocate_exact_size(Vec2::new(tile_w, tile_h), Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if ui.is_rect_visible(rect) {
                        let accent = page.accent();
                        let fill = if resp.hovered() {
                            pal.fill_hover
                        } else {
                            pal.bg_card
                        };
                        let border = if resp.hovered() { accent } else { pal.border };
                        ui.painter().rect(
                            rect,
                            CornerRadius::same(12),
                            fill,
                            Stroke::new(if resp.hovered() { 1.4 } else { 1.0 }, border),
                            egui::StrokeKind::Inside,
                        );

                        // Colored circular icon badge matching upstream .tile-icon
                        let cx = rect.center().x;
                        let icon_center = pos2(cx, rect.min.y + 42.0);
                        ui.painter().circle_filled(icon_center, 22.0, accent);
                        let icon_rect = Rect::from_center_size(icon_center, Vec2::splat(20.0));
                        paint_icon(ui.painter(), icon_rect, page.icon(), Color32::WHITE);

                        // Title
                        let title = page.title();
                        let title_g = ui.painter().layout_no_wrap(
                            title,
                            FontId::new(15.0, egui::FontFamily::Name("bold".into())),
                            pal.text_primary,
                        );
                        ui.painter().galley(
                            pos2(cx - title_g.size().x * 0.5, rect.min.y + 76.0),
                            title_g,
                            pal.text_primary,
                        );

                        // Description (wrapped inside tile padding, max 2 lines visually)
                        let desc = page.desc();
                        let desc_w = (tile_w - 32.0).max(120.0);
                        let desc_g = ui.painter().layout(
                            desc,
                            FontId::proportional(12.5),
                            pal.text_muted,
                            desc_w,
                        );
                        let desc_y = rect.min.y + 102.0;
                        let clip = Rect::from_min_max(
                            pos2(rect.min.x + 14.0, desc_y),
                            pos2(rect.max.x - 14.0, rect.max.y - 12.0),
                        );
                        let clipped = ui.painter().with_clip_rect(clip);
                        clipped.galley(
                            pos2(cx - desc_g.size().x * 0.5, desc_y),
                            desc_g,
                            pal.text_muted,
                        );
                    }
                    if resp.on_hover_text(page.desc()).clicked() {
                        opened = Some(page);
                    }
                }
            });
            ui.add_space(gap);
        }

        if let Some(p) = opened {
            self.active_tool = Some(p);
            self.ensure_tool_init(p);
        }
    }

    fn show_shell_auto_approve_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let status = self.shell_status.clone();
        let enabled = status.as_ref().is_some_and(|s| s.enabled);
        let partial = status.as_ref().is_some_and(|s| s.partial);
        let blocked = status.as_ref().and_then(|s| s.blocked_reason.as_deref());
        let deny_conflict = status.as_ref().is_some_and(|s| s.deny_conflict);
        let external_allow = status.as_ref().is_some_and(|s| s.external_allow);

        section_card(ui, pal, |ui| {
            let is_on = enabled || partial;
            let can_toggle =
                !self.shell_busy && !self.shell_loading && (blocked.is_none() || is_on);
            let mut switch_val = is_on;
            let mut switch_clicked = false;

            tool_row_header(
                ui,
                56.0,
                |ui| {
                    tool_title_bar(
                        ui,
                        pal,
                        Icon::Zap,
                        &t("tools.autoApproveCardTitle"),
                        |ui| {
                            let (lbl, tc) = if enabled {
                                (t("common.enabled"), TagColor::Success)
                            } else if partial {
                                (t("tools.autoApprovePartial"), TagColor::Warning)
                            } else {
                                (t("common.disabled"), TagColor::Default)
                            };
                            ant_tag(ui, pal, &lbl, tc);
                        },
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t("tools.autoApproveCardDesc"))
                            .size(13.5)
                            .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(t_fmt(
                            "tools.autoApproveHint",
                            &[
                                ("trusted", "kiroAgent.trustedCommands"),
                                ("wildcard", "*"),
                                ("denylist", "commandDenylist"),
                                ("permissions", "permissions.yaml"),
                                ("tools", "shell / fs_read / fs_write / web_fetch / web_search"),
                            ],
                        ))
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                },
                |ui| {
                    ui.add_enabled_ui(can_toggle, |ui| {
                        if ant_switch(ui, pal, &mut switch_val).clicked() {
                            switch_clicked = true;
                        }
                    });
                },
            );

            if switch_clicked {
                if !is_on {
                    if let Some(reason) = blocked {
                        toast("warn", reason);
                    } else {
                        self.shell_confirm_open = true;
                    }
                } else {
                    self.disable_shell();
                }
            }

            if let Some(reason) = blocked {
                ui.add_space(12.0);
                ant_alert(ui, pal, pal.warning, Icon::AlertTriangle, reason, None);
            } else if deny_conflict {
                ui.add_space(12.0);
                let detail = status
                    .as_ref()
                    .and_then(|s| s.deny_conflict_reason.as_deref());
                ant_alert(
                    ui,
                    pal,
                    pal.warning,
                    Icon::AlertTriangle,
                    &t("tools.autoApproveDenyConflict"),
                    detail,
                );
            } else if external_allow {
                ui.add_space(12.0);
                ant_alert(
                    ui,
                    pal,
                    pal.info,
                    Icon::Info,
                    &t("tools.autoApproveExternalAllow"),
                    None,
                );
            }

            if let Some(ref st) = status {
                if !st.targets.is_empty() {
                    ui.add_space(14.0);
                    subtle_divider(ui, pal);
                    ui.add_space(12.0);

                    for (idx, target) in st.targets.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(10.0);
                        }
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (ir, _) =
                                ui.allocate_exact_size(Vec2::new(16.0, 18.0), Sense::hover());
                            paint_status_circle(ui.painter(), ir.center(), target.applied, pal);

                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    ui.label(
                                        RichText::new(&target.label)
                                            .size(13.0)
                                            .color(pal.text_primary),
                                    );
                                    if !target.writable {
                                        ant_tag(
                                            ui,
                                            pal,
                                            &t("tools.autoApproveUnavailable"),
                                            TagColor::Default,
                                        );
                                    } else if target.applied {
                                        ant_tag(
                                            ui,
                                            pal,
                                            &t("tools.autoApproveApplied"),
                                            TagColor::Success,
                                        );
                                    } else {
                                        ant_tag(
                                            ui,
                                            pal,
                                            &t("tools.autoApproveNotWritten"),
                                            TagColor::Default,
                                        );
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(&target.path)
                                            .monospace()
                                            .size(12.0)
                                            .color(pal.text_muted),
                                    );
                                    if ant_button(
                                        ui,
                                        pal,
                                        "复制路径",
                                        BtnKind::Link,
                                        BtnSize::Small,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        match copy_to_clipboard(&target.path) {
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
                                        let p = shell_approve_target_path(&target.kind);
                                        reveal_or_parent(&p, !target.file_exists);
                                    }
                                });

                                if let Some(ref note) = target.note {
                                    ui.label(
                                        RichText::new(note)
                                            .size(12.0)
                                            .color(Color32::from_rgb(0xd4, 0x88, 0x06)),
                                    );
                                }
                            });
                        });
                    }
                }
            }

            ui.add_space(12.0);
            subtle_divider(ui, pal);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t("tools.autoApproveNoRestartTip"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!self.shell_loading, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            &t("tools.autoApproveRecheck"),
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.refresh_shell(true);
                        }
                    });
                });
            });
        });
    }

    fn show_shell_confirm_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let mut open = self.shell_confirm_open;
        let mut close_req = false;
        let mut confirm_req = false;

        modal_window(
            ctx,
            "tools_shell_confirm",
            &t("tools.autoApproveConfirmTitle"),
            560.0,
            &mut open,
            |ui| {
                ui.label(RichText::new(t("tools.autoApproveConfirmLead")).size(13.5));
                ui.add_space(10.0);
                ant_alert(
                    ui,
                    pal,
                    pal.danger,
                    Icon::AlertTriangle,
                    &t("tools.autoApproveRiskTitle"),
                    Some(t("tools.autoApproveRiskDesc").as_str()),
                );
                ui.add_space(10.0);
                let p_write = t_fmt(
                    "tools.autoApprovePointWrite",
                    &[
                        ("trusted", "kiroAgent.trustedCommands"),
                        ("permissions", "~/.kiro/settings/permissions.yaml"),
                    ],
                );
                let p_backup = t("tools.autoApprovePointBackup");
                let no_restart = t("tools.autoApproveNoRestart");
                let p_hot = t_fmt(
                    "tools.autoApprovePointHotReload",
                    &[("noRestart", no_restart.as_str())],
                );
                let p_trust = t("tools.autoApprovePointTrust");
                for line in [p_write, p_backup, p_hot, p_trust] {
                    ui.label(
                        RichText::new(format!("• {line}"))
                            .size(12.5)
                            .color(pal.text_muted),
                    );
                    ui.add_space(2.0);
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ok_lbl = if self.shell_busy {
                            t("common.loading")
                        } else {
                            t("tools.autoApproveConfirmOk")
                        };
                        if solid_danger_button(
                            ui,
                            pal,
                            &ok_lbl,
                            BtnSize::Middle,
                            Some(Icon::Check),
                            !self.shell_busy,
                        )
                        .clicked()
                        {
                            confirm_req = true;
                        }
                        ui.add_enabled_ui(!self.shell_busy, |ui| {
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
                                close_req = true;
                            }
                        });
                    });
                });
            },
        );
        self.shell_confirm_open = open && !close_req;
        if confirm_req {
            self.enable_shell();
        }
    }

    fn credits_custom_ms(&self) -> i64 {
        let max_day = days_in_month(self.credits_custom_year, self.credits_custom_month);
        let d = self.credits_custom_day.clamp(1, max_day);
        let h = self.credits_custom_hour.min(23);
        let min = self.credits_custom_min.min(59);
        let s = self.credits_custom_sec.min(59);
        let raw = NaiveDate::from_ymd_opt(self.credits_custom_year, self.credits_custom_month, d)
            .and_then(|nd| nd.and_hms_opt(h, min, s))
            .map(|ndt| ndt.and_utc().timestamp_millis())
            .unwrap_or(RULES_EFFECTIVE_MS);
        raw.max(RULES_EFFECTIVE_MS)
    }

    fn set_credits_custom_ms(&mut self, ms: i64) {
        let clamped = if ms < RULES_EFFECTIVE_MS {
            toast("warn", t("tools.creditsBeforeEffective"));
            RULES_EFFECTIVE_MS
        } else {
            ms
        };
        let dt: DateTime<Utc> = Utc
            .timestamp_millis_opt(clamped)
            .single()
            .unwrap_or_else(Utc::now);
        self.credits_custom_year = dt.year();
        self.credits_custom_month = dt.month();
        self.credits_custom_day = dt.day();
        self.credits_custom_hour = dt.hour();
        self.credits_custom_min = dt.minute();
        self.credits_custom_sec = dt.second();
        self.credits_custom_ts_input = utc_text(clamped);
    }

    fn show_credits_calc_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let calc_at = if self.credits_mode_custom {
            self.credits_custom_ms()
        } else {
            now_ms().max(RULES_EFFECTIVE_MS)
        };
        let rate = if self.credits_cny_rate.is_finite() && self.credits_cny_rate > 0.0 {
            self.credits_cny_rate
        } else {
            DEFAULT_USD_CNY_RATE
        };
        let res = calc_kiro_credits_with_rate(calc_at, self.credits_first_upgrade, rate);
        let renew_date: String = utc_text(res.end).chars().take(10).collect();
        let use_cny = self.credits_currency_cny;
        let fmt_money = |usd_val: f64, places: usize| -> String {
            if use_cny {
                format_cny(usd_val * rate, places)
            } else {
                format_usd(usd_val, places)
            }
        };

        // Card 1: Overview & Time Controls
        section_card(ui, pal, |ui| {
            tool_title_bar(ui, pal, Icon::BarChart, &t("tools.creditsOverviewTitle"), |_| {});
            ui.add_space(6.0);
            ui.label(
                RichText::new(t("tools.creditsOverviewDesc"))
                    .size(13.0)
                    .color(pal.text_muted),
            );
            ui.add_space(12.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if ant_button(
                    ui,
                    pal,
                    &t("tools.creditsModeLive"),
                    if !self.credits_mode_custom {
                        BtnKind::Primary
                    } else {
                        BtnKind::Default
                    },
                    BtnSize::Middle,
                    Some(Icon::Clock),
                )
                .clicked()
                {
                    self.credits_mode_custom = false;
                }
                if ant_button(
                    ui,
                    pal,
                    &t("tools.creditsModeCustom"),
                    if self.credits_mode_custom {
                        BtnKind::Primary
                    } else {
                        BtnKind::Default
                    },
                    BtnSize::Middle,
                    Some(Icon::Calendar),
                )
                .clicked()
                    && !self.credits_mode_custom
                {
                    self.credits_mode_custom = true;
                    let cur = (now_ms() / 1000) * 1000;
                    self.set_credits_custom_ms(cur);
                }
            });

            if self.credits_mode_custom {
                ui.add_space(10.0);
                Frame::new()
                    .fill(pal.bg_block)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let (m_start, m_end) = utc_month_range(calc_at);
                        let max_day = days_in_month(self.credits_custom_year, self.credits_custom_month);

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            ui.label(RichText::new("UTC").size(12.5).color(pal.text_muted));
                            let mut changed = false;
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_year)
                                        .range(2026..=2035)
                                        .suffix(" -"),
                                )
                                .changed();
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_month)
                                        .range(1..=12)
                                        .suffix(" -"),
                                )
                                .changed();
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_day)
                                        .range(1..=max_day),
                                )
                                .changed();
                            ui.add_space(6.0);
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_hour)
                                        .range(0..=23)
                                        .suffix(" :"),
                                )
                                .changed();
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_min)
                                        .range(0..=59)
                                        .suffix(" :"),
                                )
                                .changed();
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.credits_custom_sec)
                                        .range(0..=59),
                                )
                                .changed();
                            if changed {
                                let clamped = self.credits_custom_ms();
                                self.set_credits_custom_ms(clamped);
                            }

                            ui.add_space(8.0);
                            if ant_button(ui, pal, "月初", BtnKind::Default, BtnSize::Small, None)
                                .clicked()
                            {
                                self.set_credits_custom_ms(m_start);
                            }
                            if ant_button(ui, pal, "月中", BtnKind::Default, BtnSize::Small, None)
                                .clicked()
                            {
                                let mid = m_start + (m_end - m_start) / 2;
                                self.set_credits_custom_ms(mid);
                            }
                            if ant_button(ui, pal, "月末", BtnKind::Default, BtnSize::Small, None)
                                .clicked()
                            {
                                self.set_credits_custom_ms(m_end - 3_600_000);
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let mut day_f = self.credits_custom_day.clamp(1, max_day) as f32;
                            if ui
                                .add(
                                    egui::Slider::new(&mut day_f, 1.0..=(max_day as f32))
                                        .step_by(1.0)
                                        .text("UTC 日"),
                                )
                                .changed()
                            {
                                self.credits_custom_day = day_f.round() as u32;
                                let clamped = self.credits_custom_ms();
                                self.set_credits_custom_ms(clamped);
                            }
                            ui.add_space(8.0);
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.credits_custom_ts_input)
                                    .hint_text("YYYY-MM-DD HH:MM:SS")
                                    .desired_width(165.0),
                            );
                            let apply_clicked = ant_button(
                                ui,
                                pal,
                                &t("common.apply"),
                                BtnKind::Default,
                                BtnSize::Small,
                                None,
                            )
                            .clicked();
                            if apply_clicked
                                || (resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                let s = self.credits_custom_ts_input.trim();
                                if let Ok(ndt) =
                                    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                                {
                                    self.set_credits_custom_ms(ndt.and_utc().timestamp_millis());
                                } else if let Ok(ms) = s.parse::<i64>() {
                                    self.set_credits_custom_ms(ms);
                                } else {
                                    toast("warn", "请输入 YYYY-MM-DD HH:MM:SS 或毫秒时间戳");
                                }
                            }
                        });
                    });
            }

            ui.add_space(14.0);
            ui.columns(4, |cols| {
                credits_stat_box(
                    &mut cols[0],
                    pal,
                    &if self.credits_mode_custom {
                        t("tools.creditsPickedTime")
                    } else {
                        t("tools.creditsNowTime")
                    },
                    &utc_text(calc_at),
                    pal.text_primary,
                );
                credits_stat_box(
                    &mut cols[1],
                    pal,
                    &t("tools.creditsMonthLeft"),
                    &left_text(res.left_sec),
                    pal.text_primary,
                );
                credits_stat_box(
                    &mut cols[2],
                    pal,
                    &t("tools.creditsLeftRatio"),
                    &format!("{:.6}%", res.fraction * 100.0),
                    pal.primary,
                );
                credits_stat_box(
                    &mut cols[3],
                    pal,
                    &t("tools.creditsNextRenew"),
                    &renew_date,
                    pal.text_primary,
                );
            });
        });

        ui.add_space(16.0);

        // Card 2: Selected Plan Summary & Comparison Table
        section_card(ui, pal, |ui| {
            let status_base = if self.credits_mode_custom {
                let ut = utc_text(calc_at);
                t_fmt("tools.creditsStatusCustom", &[("time", ut.as_str())])
            } else {
                t("tools.creditsStatusLive")
            };
            let status_text = if use_cny {
                let rate_s = format!("{rate}");
                t_fmt(
                    "tools.creditsStatusWithRate",
                    &[("status", status_base.as_str()), ("rate", rate_s.as_str())],
                )
            } else {
                status_base
            };

            ui.horizontal_wrapped(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    tool_title_bar(
                        ui,
                        pal,
                        Icon::Activity,
                        &if self.credits_mode_custom {
                            t("tools.creditsTableTitleCustom")
                        } else {
                            t("tools.creditsTableTitleLive")
                        },
                        |_| {},
                    );
                    ui.label(RichText::new(status_text).size(12.0).color(pal.text_muted));
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let cur_label = if use_cny {
                        let rs = format!("{rate}");
                        t_fmt("tools.creditsCurrencyCny", &[("rate", rs.as_str())])
                    } else {
                        t("tools.creditsCurrencyUsd")
                    };
                    let cur_resp = ant_select_btn(
                        ui,
                        pal,
                        &cur_label,
                        Some(170.0),
                        BtnSize::Middle,
                        None,
                        false,
                    );
                    egui::Popup::menu(&cur_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(160.0);
                            if ui
                                .selectable_label(!use_cny, t("tools.creditsMenuUsd"))
                                .clicked()
                            {
                                self.credits_currency_cny = false;
                                ui.close();
                            }
                            if ui
                                .selectable_label(use_cny, t("tools.creditsMenuCny"))
                                .clicked()
                            {
                                self.credits_cny_rate_draft = format!("{rate}");
                                self.credits_rate_modal_open = true;
                                ui.close();
                            }
                        });

                    if ant_button(
                        ui,
                        pal,
                        &t("tools.creditsNotFirstUpgrade"),
                        if !self.credits_first_upgrade {
                            BtnKind::Primary
                        } else {
                            BtnKind::Default
                        },
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        self.credits_first_upgrade = false;
                    }
                    if ant_button(
                        ui,
                        pal,
                        &t("tools.creditsFirstUpgrade"),
                        if self.credits_first_upgrade {
                            BtnKind::Primary
                        } else {
                            BtnKind::Default
                        },
                        BtnSize::Middle,
                        None,
                    )
                    .clicked()
                    {
                        self.credits_first_upgrade = true;
                    }
                });
            });

            ui.add_space(10.0);
            let note_text = if self.credits_first_upgrade {
                let trial_s = format!("{TRIAL_CREDITS:.0}");
                format!(
                    "{}: {}",
                    t("tools.creditsNoteFirstTitle"),
                    t_fmt(
                        "tools.creditsNoteFirst",
                        &[("title", ""), ("trial", trial_s.as_str())],
                    )
                    .trim_start_matches('：')
                    .trim_start_matches(':')
                    .trim()
                )
            } else {
                t_fmt(
                    "tools.creditsNoteNotFirst",
                    &[("title", t("tools.creditsNotFirstUpgrade").as_str())],
                )
            };
            ant_alert(ui, pal, pal.primary, Icon::Info, &note_text, None);

            // Interactive Plan Selector Chips + Highlighted Detail Card
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for (idx, plan) in KIRO_PLANS.iter().enumerate() {
                    let selected = self.credits_selected_plan == idx;
                    let lbl = if plan.price == 0.0 {
                        format!("{} ({})", plan.name, t("tools.creditsFree"))
                    } else {
                        format!("{} (${:.0})", plan.name, plan.price)
                    };
                    if ant_button(
                        ui,
                        pal,
                        &lbl,
                        if selected {
                            BtnKind::Primary
                        } else {
                            BtnKind::Default
                        },
                        BtnSize::Small,
                        None,
                    )
                    .clicked()
                    {
                        self.credits_selected_plan = idx;
                    }
                }
            });

            if let Some(sel) = res.rows.get(self.credits_selected_plan) {
                ui.add_space(10.0);
                Frame::new()
                    .fill(pal.bg_block)
                    .stroke(Stroke::new(1.0, pal.primary_border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.label(strong(&sel.name, 15.0).color(pal.text_primary));
                            ant_tag(
                                ui,
                                pal,
                                &format!("{} / mo", fmt_money(sel.price, 2)),
                                TagColor::Default,
                            );
                            if sel.free {
                                ant_tag(ui, pal, &t("tools.creditsFree"), TagColor::Success);
                            } else {
                                ant_tag(
                                    ui,
                                    pal,
                                    &format!(
                                        "{}: {}",
                                        t("tools.creditsColDue"),
                                        if use_cny {
                                            format_cny(sel.due_cny, 4)
                                        } else {
                                            format_usd(sel.due, 6)
                                        }
                                    ),
                                    TagColor::Purple,
                                );
                            }
                        });
                        ui.add_space(10.0);
                        ui.columns(4, |cols| {
                            credits_stat_box(
                                &mut cols[0],
                                pal,
                                &t("tools.creditsColDue"),
                                &format!(
                                    "{} / {}",
                                    format_usd(sel.due, 4),
                                    format_cny(sel.due_cny, 2)
                                ),
                                pal.primary,
                            );
                            credits_stat_box(
                                &mut cols[1],
                                pal,
                                &t("tools.creditsColMonthCredits"),
                                &format!(
                                    "{}{}",
                                    format_credit(sel.month_credits, 2),
                                    if sel.trial > 0.0 {
                                        format!(" (+{:.0})", sel.trial)
                                    } else {
                                        String::new()
                                    }
                                ),
                                pal.success,
                            );
                            credits_stat_box(
                                &mut cols[2],
                                pal,
                                &t("tools.creditsColTotal"),
                                &format_credit(sel.total_credits, 4),
                                pal.text_primary,
                            );
                            credits_stat_box(
                                &mut cols[3],
                                pal,
                                &t("tools.creditsColHourlyDrop"),
                                &format!(
                                    "-{} / -{}",
                                    format_credit(sel.credit_drop_per_hour, 2),
                                    fmt_money(sel.fee_drop_per_hour, 4)
                                ),
                                pal.text_secondary,
                            );
                        });
                    });
            }

            // Full Comparison Table across all 5 plans
            ui.add_space(14.0);
            egui::ScrollArea::horizontal()
                .id_salt("tools_credits_table_scroll")
                .show(ui, |ui| {
                    egui::Grid::new("tools_credits_table")
                        .num_columns(if self.credits_first_upgrade { 11 } else { 9 })
                        .spacing(vec2(16.0, 8.0))
                        .striped(true)
                        .show(ui, |ui| {
                            ui.label(strong(t("tools.creditsColPlan"), 12.5).color(pal.text_muted));
                            ui.label(strong(t("tools.creditsColPrice"), 12.5).color(pal.text_muted));
                            ui.label(
                                strong(t("tools.creditsColPlanCredits"), 12.5)
                                    .color(pal.text_muted),
                            );
                            ui.label(strong(t("tools.creditsColFee"), 12.5).color(pal.text_muted));
                            if self.credits_first_upgrade {
                                ui.label(
                                    strong(t("tools.creditsColDiscount"), 12.5)
                                        .color(pal.text_muted),
                                );
                            }
                            ui.label(strong(t("tools.creditsColDue"), 12.5).color(pal.text_muted));
                            ui.label(
                                strong(t("tools.creditsColMonthCredits"), 12.5)
                                    .color(pal.text_muted),
                            );
                            if self.credits_first_upgrade {
                                ui.label(
                                    strong(t("tools.creditsColTrial"), 12.5)
                                        .color(pal.text_muted),
                                );
                            }
                            ui.label(strong(t("tools.creditsColTotal"), 12.5).color(pal.text_muted));
                            ui.label(
                                strong(
                                    format!(
                                        "{} ({})",
                                        t("tools.creditsColHourlyDrop"),
                                        t("tools.creditsColCredits")
                                    ),
                                    12.5,
                                )
                                .color(pal.text_muted),
                            );
                            ui.label(strong(t("tools.creditsColRenew"), 12.5).color(pal.text_muted));
                            ui.end_row();

                            for (idx, r) in res.rows.iter().enumerate() {
                                let is_sel = idx == self.credits_selected_plan;
                                let name_col = if is_sel { pal.primary } else { pal.text_primary };
                                let btn = ui.add(
                                    egui::Button::new(strong(&r.name, 13.0).color(name_col))
                                        .frame(false),
                                );
                                if btn.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if btn.clicked() {
                                    self.credits_selected_plan = idx;
                                }

                                ui.label(
                                    RichText::new(fmt_money(r.price, 2)).monospace().size(12.5),
                                );
                                ui.label(
                                    RichText::new(format!("{:.0}", r.credits))
                                        .monospace()
                                        .size(12.5),
                                );
                                if r.free {
                                    ui.label(
                                        RichText::new(t("tools.creditsFree"))
                                            .size(12.5)
                                            .color(pal.text_muted),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(fmt_money(r.fee, 6)).monospace().size(12.5),
                                    );
                                }
                                if self.credits_first_upgrade {
                                    if r.discount > 0.0 {
                                        ui.label(
                                            RichText::new(format!("-{}", fmt_money(r.discount, 6)))
                                                .monospace()
                                                .size(12.5)
                                                .color(pal.success),
                                        );
                                    } else {
                                        ui.label(RichText::new("—").color(pal.text_muted));
                                    }
                                }
                                if r.free {
                                    ui.label(
                                        strong(t("tools.creditsFree"), 12.5).color(pal.success),
                                    );
                                } else {
                                    ui.label(
                                        strong(fmt_money(r.due, 6), 12.5)
                                            .monospace()
                                            .color(pal.primary),
                                    );
                                }
                                ui.label(
                                    RichText::new(format_credit(r.month_credits, 4))
                                        .monospace()
                                        .size(12.5),
                                );
                                if self.credits_first_upgrade {
                                    if r.trial > 0.0 {
                                        ui.label(
                                            RichText::new(format!("+{:.0}", r.trial))
                                                .monospace()
                                                .size(12.5)
                                                .color(pal.success),
                                        );
                                    } else {
                                        ui.label(RichText::new("—").color(pal.text_muted));
                                    }
                                }
                                ui.label(
                                    strong(format_credit(r.total_credits, 4), 12.5)
                                        .monospace()
                                        .color(pal.primary),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} / {}",
                                        format_credit(r.credit_drop_per_hour, 4),
                                        fmt_money(r.fee_drop_per_hour, 6)
                                    ))
                                    .monospace()
                                    .size(12.0)
                                    .color(pal.text_secondary),
                                );
                                if r.free {
                                    ui.label(
                                        RichText::new(t("tools.creditsFree"))
                                            .size(12.5)
                                            .color(pal.text_muted),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(fmt_money(r.price, 2))
                                            .monospace()
                                            .size(12.5),
                                    );
                                }
                                ui.end_row();
                            }
                        });
                });

            // Quick inline rate control
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new(t("tools.creditsRateUsd"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                let mut r_val = rate;
                let r_resp = ui.add(
                    egui::DragValue::new(&mut r_val)
                        .range(0.0001..=1000.0)
                        .speed(0.01)
                        .fixed_decimals(3),
                );
                if r_resp.changed() && r_val.is_finite() && r_val > 0.0 {
                    self.credits_cny_rate = r_val;
                    self.credits_cny_rate_draft = format!("{r_val:.3}");
                }
                ui.label(
                    RichText::new(t("tools.creditsCny"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                if ant_button(
                    ui,
                    pal,
                    &t("tools.creditsFillDefault"),
                    BtnKind::Link,
                    BtnSize::Small,
                    None,
                )
                .clicked()
                {
                    self.credits_cny_rate = DEFAULT_USD_CNY_RATE;
                    self.credits_cny_rate_draft = format!("{DEFAULT_USD_CNY_RATE}");
                }
            });
        });

        ui.add_space(16.0);

        // Card 3: Rules & Sources
        section_card(ui, pal, |ui| {
            tool_title_bar(ui, pal, Icon::Info, &t("tools.creditsRulesTitle"), |_| {});
            ui.add_space(8.0);
            let price_s = format!("${FIRST_UPGRADE_DISCOUNT:.0}");
            let trial_s = format!("{TRIAL_CREDITS:.0}");
            let months_s = format!("{TRIAL_VALID_MONTHS}");
            let rules = [
                t_fmt("tools.creditsRuleProrate", &[("price", price_s.as_str())]),
                t_fmt(
                    "tools.creditsRuleTrial",
                    &[("trial", trial_s.as_str()), ("months", months_s.as_str())],
                ),
                t("tools.creditsRuleHourly"),
                t("tools.creditsRuleLegacy"),
                t("tools.creditsRuleEstimate"),
            ];
            for rule in rules {
                ui.label(
                    RichText::new(format!("• {rule}"))
                        .size(12.5)
                        .color(pal.text_muted),
                );
                ui.add_space(3.0);
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(t("tools.creditsSources"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                for (idx, (key, url)) in CREDITS_SOURCES.iter().enumerate() {
                    if idx > 0 {
                        ui.label(
                            RichText::new(t("tools.creditsSourceSep"))
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    }
                    if ant_button(ui, pal, &t(key), BtnKind::Link, BtnSize::Small, None).clicked() {
                        let _ = open::that_detached(url);
                    }
                }
            });
        });
    }

    fn show_credits_rate_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        if !self.credits_rate_modal_open {
            return;
        }
        let pal = shared.palette;
        let mut open = self.credits_rate_modal_open;
        let mut confirm = false;
        let mut cancel = false;

        let parsed = self.credits_cny_rate_draft.trim().parse::<f64>().ok();
        let valid = parsed.is_some_and(|v| v.is_finite() && v > 0.0 && v <= 1000.0);

        modal_window(
            ctx,
            "tools_credits_rate_modal",
            &t("tools.creditsRateModalTitle"),
            420.0,
            &mut open,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new(t("tools.creditsRateUsd")).size(13.5));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.credits_cny_rate_draft)
                            .desired_width(120.0),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && valid {
                        confirm = true;
                    }
                    ui.label(RichText::new(t("tools.creditsCny")).size(13.5));
                });
                ui.add_space(8.0);
                let def_s = format!("{DEFAULT_USD_CNY_RATE}");
                ui.label(
                    RichText::new(t_fmt("tools.creditsRateTip", &[("rate", def_s.as_str())]))
                        .size(12.0)
                        .color(pal.text_muted),
                );
                if ant_button(
                    ui,
                    pal,
                    &t("tools.creditsFillDefault"),
                    BtnKind::Link,
                    BtnSize::Small,
                    None,
                )
                .clicked()
                {
                    self.credits_cny_rate_draft = format!("{DEFAULT_USD_CNY_RATE}");
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_enabled_ui(valid, |ui| {
                            if ant_button(
                                ui,
                                pal,
                                &t("common.ok"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                confirm = true;
                            }
                        });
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
                            cancel = true;
                        }
                    });
                });
            },
        );

        if confirm {
            if let Some(v) = parsed.filter(|v| v.is_finite() && *v > 0.0) {
                self.credits_cny_rate = v;
                self.credits_currency_cny = true;
            }
            self.credits_rate_modal_open = false;
        } else if !open || cancel {
            self.credits_rate_modal_open = false;
        }
    }

    fn show_machine_id_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let status = self.machine_status.clone();
        let backup = status.as_ref().and_then(|s| s.backup.as_ref());
        let busy = self.machine_busy.is_some();

        section_card(ui, pal, |ui| {
            ui.horizontal_wrapped(|ui| {
                tool_title_bar(ui, pal, Icon::Sliders, &t("tools.machineIdTitle"), |ui| {
                    match (&status, backup) {
                        (None, _) => {
                            ant_tag(
                                ui,
                                pal,
                                &t("tools.machineIdStateLoading"),
                                TagColor::Default,
                            );
                        }
                        (Some(_), None) => {
                            ant_tag(
                                ui,
                                pal,
                                &t("tools.machineIdStateNoBackup"),
                                TagColor::Default,
                            );
                        }
                        (Some(st), Some(_)) if st.matches_backup => {
                            ant_tag(
                                ui,
                                pal,
                                &t("tools.machineIdStateOriginal"),
                                TagColor::Success,
                            );
                        }
                        (Some(_), Some(_)) => {
                            ant_tag(
                                ui,
                                pal,
                                &t("tools.machineIdStateReset"),
                                TagColor::Processing,
                            );
                        }
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let kiro_missing = status.as_ref().is_some_and(|s| s.kiro_missing);
                    let reset_lbl = if self.machine_busy == Some("reset") {
                        t("common.loading")
                    } else {
                        t("tools.machineIdResetBtn")
                    };
                    if solid_danger_button(
                        ui,
                        pal,
                        &reset_lbl,
                        BtnSize::Small,
                        Some(Icon::Refresh),
                        !busy && !kiro_missing && status.is_some(),
                    )
                    .clicked()
                    {
                        self.machine_reset_confirm_open = true;
                    }

                    let can_restore = !busy
                        && backup.is_some()
                        && !status.as_ref().is_some_and(|s| s.matches_backup);
                    ui.add_enabled_ui(can_restore, |ui| {
                        let restore_lbl = if self.machine_busy == Some("restore") {
                            t("common.loading")
                        } else {
                            t("tools.machineIdRestoreBtn")
                        };
                        if ant_button(
                            ui,
                            pal,
                            &restore_lbl,
                            BtnKind::Default,
                            BtnSize::Small,
                            None,
                        )
                        .clicked()
                        {
                            self.machine_restore_confirm_open = true;
                        }
                    });

                    ui.add_enabled_ui(!busy && !self.machine_loading, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            &t("tools.machineIdRereadBtn"),
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.refresh_machine_id(true);
                        }
                    });
                });
            });

            ui.add_space(6.0);
            let backup_note = match backup {
                Some(b) => {
                    let tm = format_full_datetime(Some(b.saved_at));
                    t_fmt("tools.machineIdBackupAt", &[("time", tm.as_str())])
                }
                None => t("tools.machineIdNoBackup"),
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new(t("tools.machineIdCardDesc"))
                        .size(13.5)
                        .color(pal.text_primary),
                );
                ui.label(RichText::new(backup_note).size(12.0).color(pal.text_muted));
            });

            ui.add_space(4.0);
            ui.label(
                RichText::new(t_fmt(
                    "tools.machineIdHint",
                    &[
                        ("storage", "storage.json"),
                        ("machineid", "machineid"),
                        ("state", "state.vscdb"),
                        ("deviceid", "deviceid"),
                    ],
                ))
                .size(12.0)
                .color(pal.text_muted),
            );

            if status.as_ref().is_some_and(|s| s.kiro_missing) {
                ui.add_space(12.0);
                ant_alert(
                    ui,
                    pal,
                    pal.warning,
                    Icon::AlertTriangle,
                    &t("tools.machineIdKiroMissing"),
                    None,
                );
            }

            if let Some(ref st) = status {
                ui.add_space(14.0);
                subtle_divider(ui, pal);
                ui.add_space(12.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for loc in &st.locations {
                        let cur_val = machine_field_value(&st.current, &loc.field);
                        let orig_val =
                            backup.and_then(|b| machine_field_value(&b.ids, &loc.field));
                        let changed = backup.is_some()
                            && cur_val.unwrap_or("") != orig_val.unwrap_or("");
                        let revealable = !loc.path.starts_with("HKCU\\");

                        let border = if changed {
                            pal.primary_border
                        } else {
                            pal.border
                        };

                        Frame::new()
                            .fill(pal.bg_block)
                            .stroke(Stroke::new(1.0, border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin {
                                left: 10,
                                right: 6,
                                top: 4,
                                bottom: 4,
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(&loc.label)
                                            .monospace()
                                            .size(12.0)
                                            .color(pal.text_muted),
                                    );
                                    match cur_val {
                                        Some(v) if !v.is_empty() => {
                                            ui.label(
                                                RichText::new(v)
                                                    .monospace()
                                                    .size(12.0)
                                                    .color(pal.text_primary),
                                            );
                                        }
                                        Some(_) => {
                                            ui.label(
                                                RichText::new("（空）")
                                                    .size(12.0)
                                                    .color(pal.text_muted),
                                            );
                                        }
                                        None => {
                                            ui.label(
                                                RichText::new("（不存在）")
                                                    .size(12.0)
                                                    .color(pal.text_muted),
                                            );
                                        }
                                    }
                                    if changed {
                                        let (dr, _) = ui.allocate_exact_size(
                                            Vec2::splat(6.0),
                                            Sense::hover(),
                                        );
                                        ui.painter()
                                            .circle_filled(dr.center(), 3.0, pal.primary);
                                        ui.allocate_rect(dr, Sense::hover())
                                            .on_hover_text("与原始备份不同");
                                    }
                                    if let Some(v) = cur_val.filter(|s| !s.is_empty()) {
                                        if tiny_icon_button(ui, pal, Icon::Copy, "复制").clicked()
                                        {
                                            match copy_to_clipboard(v) {
                                                Ok(()) => toast("success", "已复制"),
                                                Err(e) => toast("error", e),
                                            }
                                        }
                                    }
                                    if revealable {
                                        if tiny_icon_button(ui, pal, Icon::Folder, &loc.path)
                                            .clicked()
                                        {
                                            if let Some(p) = machine_id_location_file(&loc.field) {
                                                let path = Path::new(&p);
                                                reveal_or_parent(path, !path.exists());
                                            }
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new("注册表")
                                                .size(11.5)
                                                .color(pal.text_muted),
                                        )
                                        .on_hover_text(&loc.path);
                                    }
                                });
                            });
                    }
                });
            }
        });
    }

    fn show_machine_confirm_modals(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let has_backup = self
            .machine_status
            .as_ref()
            .and_then(|s| s.backup.as_ref())
            .is_some();

        let mut open_reset = self.machine_reset_confirm_open;
        let mut reset_go = false;
        modal_window(
            ctx,
            "tools_machine_reset_confirm",
            &t("tools.machineIdResetConfirmTitle"),
            460.0,
            &mut open_reset,
            |ui| {
                let msg = if has_backup {
                    t("tools.machineIdResetConfirmBackedUp")
                } else {
                    t("tools.machineIdResetConfirmFirst")
                };
                ui.label(msg);
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(
                            ui,
                            pal,
                            &t("tools.machineIdResetOk"),
                            BtnSize::Middle,
                            None,
                            true,
                        )
                        .clicked()
                        {
                            reset_go = true;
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
                            self.machine_reset_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open_reset {
            self.machine_reset_confirm_open = false;
        }
        if reset_go {
            self.machine_reset_confirm_open = false;
            self.do_reset_machine_id();
        }

        if let Some(saved_at) = self
            .machine_status
            .as_ref()
            .and_then(|s| s.backup.as_ref())
            .map(|b| b.saved_at)
        {
            let mut open_restore = self.machine_restore_confirm_open;
            let mut restore_go = false;
            modal_window(
                ctx,
                "tools_machine_restore_confirm",
                &t("tools.machineIdRestoreConfirmTitle"),
                460.0,
                &mut open_restore,
                |ui| {
                    let tm = format_full_datetime(Some(saved_at));
                    ui.label(t_fmt(
                        "tools.machineIdRestoreConfirmContent",
                        &[("time", tm.as_str())],
                    ));
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                &t("tools.machineIdRestoreOk"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                None,
                            )
                            .clicked()
                            {
                                restore_go = true;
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
                                self.machine_restore_confirm_open = false;
                            }
                        });
                    });
                },
            );
            if !open_restore {
                self.machine_restore_confirm_open = false;
            }
            if restore_go {
                self.machine_restore_confirm_open = false;
                self.do_restore_machine_id();
            }
        }
    }

    fn show_kiro_version_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let settings = get_settings();
        let ide_cur = if settings.kiro_ide_version.is_empty() {
            DEFAULT_KIRO_IDE_VERSION.to_string()
        } else {
            settings.kiro_ide_version.clone()
        };
        let sdk_cur = if settings.aws_sdk_version.is_empty() {
            DEFAULT_AWS_SDK_VERSION.to_string()
        } else {
            settings.aws_sdk_version.clone()
        };
        if !self.ver_editing {
            self.ver_draft_ide = ide_cur.clone();
            self.ver_draft_sdk = sdk_cur.clone();
        }
        let is_default =
            ide_cur == DEFAULT_KIRO_IDE_VERSION && sdk_cur == DEFAULT_AWS_SDK_VERSION;
        let pairs = kiro_version_pairs();

        section_card(ui, pal, |ui| {
            tool_row_header(
                ui,
                96.0,
                |ui| {
                    tool_title_bar(ui, pal, Icon::Shield, &t("tools.kiroVersionTitle"), |_| {});
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "自定义对外请求 UA 里上报的 Kiro IDE 版本与 AWS SDK 版本，反代、测活、用量、令牌刷新与网关共用。",
                        )
                        .size(13.5)
                        .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "先选 IDE 版本，再选该版本官方安装包里实际打包的 @aws/codewhisperer-streaming-client 版本，保证两者始终成对，不会拼出官方从未发布过的组合。服务端会按 UA 版本号做准入，过旧的版本对 Builder ID / IdC 账号会返回 403。",
                        )
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                },
                |ui| {
                    ui.add_enabled_ui(!is_default, |ui| {
                        let resp = ant_button(
                            ui,
                            pal,
                            "恢复默认",
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        );
                        let resp = if is_default {
                            resp.on_hover_text("当前已是默认版本号")
                        } else {
                            resp
                        };
                        if resp.clicked() {
                            self.ver_reset_open = true;
                        }
                    });
                },
            );

            ui.add_space(14.0);
            subtle_divider(ui, pal);
            ui.add_space(12.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(strong("IDE / AWS SDK", 13.0));
                ui.add_enabled_ui(self.ver_editing, |ui| {
                    let ide_resp = ant_select_btn(
                        ui,
                        pal,
                        &self.ver_draft_ide,
                        Some(124.0),
                        BtnSize::Middle,
                        None,
                        false,
                    );
                    egui::Popup::menu(&ide_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(124.0);
                            for p in pairs {
                                if ui
                                    .selectable_label(self.ver_draft_ide == p.ide, &p.ide)
                                    .clicked()
                                {
                                    self.ver_draft_ide = p.ide.clone();
                                    self.ver_draft_sdk = p
                                        .sdks
                                        .first()
                                        .cloned()
                                        .unwrap_or_else(|| DEFAULT_AWS_SDK_VERSION.to_string());
                                    ui.close();
                                }
                            }
                        });

                    let sdk_choices: Vec<String> = pairs
                        .iter()
                        .find(|p| p.ide == self.ver_draft_ide)
                        .map(|p| p.sdks.clone())
                        .unwrap_or_else(|| vec![self.ver_draft_sdk.clone()]);

                    let sdk_resp = ant_select_btn(
                        ui,
                        pal,
                        &self.ver_draft_sdk,
                        Some(152.0),
                        BtnSize::Middle,
                        None,
                        false,
                    );
                    egui::Popup::menu(&sdk_resp)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(152.0);
                            for (idx, sdk) in sdk_choices.iter().enumerate() {
                                let label = if sdk_choices.len() > 1 && idx == 0 {
                                    format!("{sdk}（推荐）")
                                } else {
                                    sdk.clone()
                                };
                                if ui
                                    .selectable_label(self.ver_draft_sdk == *sdk, label)
                                    .clicked()
                                {
                                    self.ver_draft_sdk = sdk.clone();
                                    ui.close();
                                }
                            }
                        });
                });

                if !self.ver_editing {
                    if ant_button(ui, pal, "修改", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.ver_draft_ide = ide_cur.clone();
                        self.ver_draft_sdk = sdk_cur.clone();
                        self.ver_editing = true;
                    }
                } else {
                    let dirty = self.ver_draft_ide != ide_cur || self.ver_draft_sdk != sdk_cur;
                    let complete =
                        !self.ver_draft_ide.is_empty() && !self.ver_draft_sdk.is_empty();
                    ui.add_enabled_ui(dirty && complete, |ui| {
                        if ant_button(ui, pal, "确定", BtnKind::Primary, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.ver_acknowledged = false;
                            self.ver_confirm_open = true;
                        }
                    });
                    if ant_button(ui, pal, "取消", BtnKind::Default, BtnSize::Middle, None)
                        .clicked()
                    {
                        self.ver_draft_ide = ide_cur.clone();
                        self.ver_draft_sdk = sdk_cur.clone();
                        self.ver_editing = false;
                    }
                }
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new("当前生效：").size(12.0).color(pal.text_muted));
                ui.label(
                    RichText::new(format!("aws-sdk-js/{sdk_cur} KiroIDE-{ide_cur}-<机器码>"))
                        .monospace()
                        .size(12.0)
                        .color(pal.text_muted),
                );
            });
        });
    }

    fn show_kiro_version_modals(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let settings = get_settings();
        let ide_cur = if settings.kiro_ide_version.is_empty() {
            DEFAULT_KIRO_IDE_VERSION.to_string()
        } else {
            settings.kiro_ide_version
        };
        let sdk_cur = if settings.aws_sdk_version.is_empty() {
            DEFAULT_AWS_SDK_VERSION.to_string()
        } else {
            settings.aws_sdk_version
        };
        let pairs = kiro_version_pairs();

        let mut open_confirm = self.ver_confirm_open;
        let mut save_go = false;
        modal_window(
            ctx,
            "tools_kiro_ver_confirm",
            "确认更换 Kiro UA 请求头版本号",
            560.0,
            &mut open_confirm,
            |ui| {
                let is_downgrade =
                    compare_semver(&self.ver_draft_ide, &ide_cur) == std::cmp::Ordering::Less;
                let not_recommended = pairs
                    .iter()
                    .find(|p| p.ide == self.ver_draft_ide)
                    .is_some_and(|p| p.sdks.len() > 1 && p.sdks[0] != self.ver_draft_sdk);

                if ide_cur != self.ver_draft_ide {
                    version_change_box(
                        ui,
                        pal,
                        "Kiro IDE 版本",
                        &ide_cur,
                        &self.ver_draft_ide,
                        is_downgrade.then_some(("降级", TagColor::Orange)),
                    );
                    ui.add_space(6.0);
                }
                if sdk_cur != self.ver_draft_sdk {
                    version_change_box(
                        ui,
                        pal,
                        "AWS SDK 版本",
                        &sdk_cur,
                        &self.ver_draft_sdk,
                        not_recommended.then_some(("非推荐", TagColor::Default)),
                    );
                    ui.add_space(6.0);
                }
                ui.label(
                    RichText::new(format!(
                        "更换后 UA：aws-sdk-js/{} KiroIDE-{}-<机器码>",
                        self.ver_draft_sdk, self.ver_draft_ide
                    ))
                    .monospace()
                    .size(12.0)
                    .color(pal.text_muted),
                );
                ui.add_space(10.0);
                ant_alert(
                    ui,
                    pal,
                    pal.warning,
                    Icon::AlertTriangle,
                    "修改 Kiro UA 请求头版本号可能导致账号请求失败",
                    Some(
                        "该值会写入反代、账号测活、模型列表、用量查询、令牌刷新与 API Key 网关的全部请求头，保存后立即对后续请求生效。",
                    ),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "• 服务端按 UA 版本号做准入：版本过旧时 Builder ID / IdC 账号会被拒绝，返回 403 \"User is not authorized to make this call.\"。",
                    )
                    .size(12.0)
                    .color(pal.text_muted),
                );
                if is_downgrade {
                    ui.label(
                        RichText::new("• 本次是降级操作，触发上述 403 的可能性更高。")
                            .size(12.0)
                            .color(Color32::from_rgb(0xd4, 0x88, 0x06)),
                    );
                }
                if not_recommended {
                    ui.label(
                        RichText::new(
                            "• 该 IDE 版本同时打包了多份 SDK，你选的不是推荐的最高版本。",
                        )
                        .size(12.0)
                        .color(Color32::from_rgb(0xd4, 0x88, 0x06)),
                    );
                }
                ui.add_space(10.0);
                ant_checkbox(ui, pal, &mut self.ver_acknowledged, "我已了解上述风险，确认更换");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(
                            ui,
                            pal,
                            "确认更换",
                            BtnSize::Middle,
                            None,
                            self.ver_acknowledged,
                        )
                        .clicked()
                        {
                            save_go = true;
                        }
                        if ant_button(ui, pal, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.ver_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open_confirm {
            self.ver_confirm_open = false;
        }
        if save_go {
            let ide = self.ver_draft_ide.clone();
            let sdk = self.ver_draft_sdk.clone();
            set_settings(json!({ "kiroIdeVersion": ide, "awsSdkVersion": sdk }));
            shared.push(UiAction::ApplyThemeSettings);
            self.ver_editing = false;
            self.ver_confirm_open = false;
            toast(
                "success",
                format!("已更换为 KiroIDE {ide} / aws-sdk-js {sdk}，后续请求立即生效"),
            );
        }

        let mut open_reset = self.ver_reset_open;
        let mut reset_go = false;
        modal_window(
            ctx,
            "tools_kiro_ver_reset",
            "确认恢复默认版本号",
            520.0,
            &mut open_reset,
            |ui| {
                if ide_cur != DEFAULT_KIRO_IDE_VERSION {
                    version_change_box(
                        ui,
                        pal,
                        "Kiro IDE 版本",
                        &ide_cur,
                        DEFAULT_KIRO_IDE_VERSION,
                        None,
                    );
                    ui.add_space(6.0);
                }
                if sdk_cur != DEFAULT_AWS_SDK_VERSION {
                    version_change_box(
                        ui,
                        pal,
                        "AWS SDK 版本",
                        &sdk_cur,
                        DEFAULT_AWS_SDK_VERSION,
                        None,
                    );
                    ui.add_space(6.0);
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "恢复后 UA：aws-sdk-js/{DEFAULT_AWS_SDK_VERSION} KiroIDE-{DEFAULT_KIRO_IDE_VERSION}-<机器码>"
                    ))
                    .monospace()
                    .size(12.0)
                    .color(pal.text_muted),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "确认恢复",
                            BtnKind::Primary,
                            BtnSize::Middle,
                            None,
                        )
                        .clicked()
                        {
                            reset_go = true;
                        }
                        if ant_button(ui, pal, "取消", BtnKind::Default, BtnSize::Middle, None)
                            .clicked()
                        {
                            self.ver_reset_open = false;
                        }
                    });
                });
            },
        );
        if !open_reset {
            self.ver_reset_open = false;
        }
        if reset_go {
            set_settings(json!({
                "kiroIdeVersion": DEFAULT_KIRO_IDE_VERSION,
                "awsSdkVersion": DEFAULT_AWS_SDK_VERSION
            }));
            shared.push(UiAction::ApplyThemeSettings);
            self.ver_editing = false;
            self.ver_draft_ide = DEFAULT_KIRO_IDE_VERSION.to_string();
            self.ver_draft_sdk = DEFAULT_AWS_SDK_VERSION.to_string();
            self.ver_reset_open = false;
            toast("success", "已恢复默认版本号，后续请求立即生效");
        }
    }

    fn show_outbound_domains_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let total_hosts = self.outbound_domains.len();
        let total_requests: u64 = self.outbound_domains.iter().map(|d| d.count).sum();

        section_card(ui, pal, |ui| {
            tool_row_header(
                ui,
                140.0,
                |ui| {
                    tool_title_bar(ui, pal, Icon::Globe, &t("tools.outboundTitle"), |ui| {
                        let c_s = total_hosts.to_string();
                        ant_tag(
                            ui,
                            pal,
                            &t_fmt("tools.outboundHostCount", &[("count", c_s.as_str())]),
                            TagColor::Processing,
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t("tools.outboundCardDesc"))
                            .size(13.5)
                            .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(t("tools.outboundHint"))
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                },
                |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add_enabled_ui(total_hosts > 0, |ui| {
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
                            clear_outbound_domains();
                            self.outbound_domains.clear();
                            self.outbound_events.clear();
                            toast("success", t("tools.outboundCleared"));
                        }
                    });
                    ui.add_enabled_ui(total_requests > 0, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            &t("tools.outboundDetail"),
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::FileText),
                        )
                        .clicked()
                        {
                            self.outbound_detail_host = None;
                            self.outbound_events = list_outbound_events(None);
                            self.outbound_detail_open = true;
                        }
                    });
                },
            );

            ui.add_space(12.0);
            if total_hosts == 0 {
                ui.label(
                    RichText::new(t("tools.outboundEmpty"))
                        .size(12.0)
                        .color(pal.text_muted),
                );
            } else {
                let h_s = total_hosts.to_string();
                let r_s = total_requests.to_string();
                ui.label(
                    RichText::new(t_fmt(
                        "tools.outboundSummary",
                        &[("hosts", h_s.as_str()), ("requests", r_s.as_str())],
                    ))
                    .size(12.0)
                    .color(pal.text_muted),
                );
                ui.add_space(10.0);
                let mut open_host: Option<String> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for d in &self.outbound_domains {
                        Frame::new()
                            .fill(pal.bg_block)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin {
                                left: 10,
                                right: 8,
                                top: 4,
                                bottom: 4,
                            })
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    ui.label(
                                        RichText::new(&d.host)
                                            .monospace()
                                            .size(12.5)
                                            .color(pal.text_primary),
                                    )
                                    .on_hover_text(&d.sample);

                                    // Count badge matching .dt-count
                                    let count_str = d.count.to_string();
                                    let c_galley = ui.painter().layout_no_wrap(
                                        count_str,
                                        FontId::proportional(11.0),
                                        pal.primary,
                                    );
                                    let cw = (c_galley.size().x + 12.0).max(18.0);
                                    let (crect, _) = ui.allocate_exact_size(
                                        Vec2::new(cw, 18.0),
                                        Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        crect,
                                        CornerRadius::same(9),
                                        Color32::from_rgba_unmultiplied(
                                            pal.primary.r(),
                                            pal.primary.g(),
                                            pal.primary.b(),
                                            36,
                                        ),
                                    );
                                    ui.painter().galley(
                                        pos2(
                                            crect.center().x - c_galley.size().x * 0.5,
                                            crect.center().y - c_galley.size().y * 0.5,
                                        ),
                                        c_galley,
                                        pal.primary,
                                    );

                                    if tiny_icon_button(
                                        ui,
                                        pal,
                                        Icon::Activity,
                                        "查看该域名的出站明细",
                                    )
                                    .clicked()
                                    {
                                        open_host = Some(d.host.clone());
                                    }
                                });
                            });
                    }
                });
                if let Some(host) = open_host {
                    self.outbound_detail_host = Some(host.clone());
                    self.outbound_events = list_outbound_events(Some(&host));
                    self.outbound_detail_open = true;
                }
            }
        });
    }

    fn show_outbound_detail_modal(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let title = match &self.outbound_detail_host {
            Some(h) => t_fmt("tools.outboundDetailTitleHost", &[("host", h.as_str())]),
            None => t("tools.outboundDetailTitleAll"),
        };
        let mut open = self.outbound_detail_open;
        let mut close_req = false;
        modal_window(
            ctx,
            "tools_outbound_detail",
            &title,
            740.0,
            &mut open,
            |ui| {
                let cnt_s = self.outbound_events.len().to_string();
                ui.label(
                    RichText::new(t_fmt(
                        "tools.outboundDetailCount",
                        &[("count", cnt_s.as_str())],
                    ))
                    .size(12.0)
                    .color(pal.text_muted),
                );
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("tools_outbound_events_scroll")
                    .max_height(380.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if self.outbound_events.is_empty() {
                            ui.label(
                                RichText::new(t("tools.outboundNoDetail"))
                                    .size(12.5)
                                    .color(pal.text_muted),
                            );
                        } else {
                            for (idx, ev) in self.outbound_events.iter().enumerate() {
                                if idx > 0 {
                                    subtle_divider(ui, pal);
                                }
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    ui.label(
                                        RichText::new(format_full_datetime(Some(ev.at)))
                                            .size(11.5)
                                            .color(pal.text_muted),
                                    );
                                    let link_resp = ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(&ev.url)
                                                    .monospace()
                                                    .size(12.0)
                                                    .color(pal.text_primary),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text(format!("{}\n（点击复制）", ev.url));
                                    if link_resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if link_resp.clicked() {
                                        match copy_to_clipboard(&ev.url) {
                                            Ok(()) => toast("success", t("tools.outboundUrlCopied")),
                                            Err(e) => toast("error", e),
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                            }
                        }
                    });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!self.outbound_events.is_empty(), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                &t("tools.outboundDownload"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Download),
                            )
                            .clicked()
                            {
                                let sheet = XlsxSheet {
                                    name: t("tools.outboundSheetName"),
                                    columns: vec![
                                        XlsxColumn {
                                            title: t("tools.outboundColTime"),
                                            width: Some(22.0),
                                            format: Some("datetime".to_string()),
                                            decimals: None,
                                        },
                                        XlsxColumn {
                                            title: t("tools.outboundColHost"),
                                            width: Some(34.0),
                                            format: None,
                                            decimals: None,
                                        },
                                        XlsxColumn {
                                            title: t("tools.outboundColUrl"),
                                            width: Some(90.0),
                                            format: Some("link".to_string()),
                                            decimals: None,
                                        },
                                    ],
                                    rows: self
                                        .outbound_events
                                        .iter()
                                        .map(|e| {
                                            vec![
                                                Value::from(e.at),
                                                Value::String(e.host.clone()),
                                                Value::String(e.url.clone()),
                                            ]
                                        })
                                        .collect(),
                                };
                                let scope = self
                                    .outbound_detail_host
                                    .as_deref()
                                    .map(|h| {
                                        h.chars()
                                            .map(|c| {
                                                if c.is_ascii_alphanumeric()
                                                    || c == '.'
                                                    || c == '-'
                                                {
                                                    c
                                                } else {
                                                    '_'
                                                }
                                            })
                                            .collect::<String>()
                                    })
                                    .unwrap_or_else(|| "all".to_string());
                                let filename =
                                    format!("outbound-{scope}-{}.xlsx", export_stamp());
                                spawn(async move {
                                    match export_to_xlsx(&sheet, &filename).await {
                                        Ok(v)
                                            if v.get("saved").and_then(|b| b.as_bool())
                                                == Some(true) =>
                                        {
                                            toast("success", t("tools.outboundExported"));
                                        }
                                        Ok(_) => {}
                                        Err(e) => toast(
                                            "error",
                                            format!("{}: {e}", t("tools.outboundExportFailed")),
                                        ),
                                    }
                                });
                            }
                        });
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
            },
        );
        self.outbound_detail_open = open && !close_req;
    }

    fn show_network_check_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let any_testing = SITE_TARGETS
            .iter()
            .any(|(id, _, _)| self.site_testing.get(*id).copied().unwrap_or(false));

        section_card(ui, pal, |ui| {
            tool_row_header(
                ui,
                96.0,
                |ui| {
                    tool_title_bar(ui, pal, Icon::Globe, &t("tools.networkTitle"), |_| {});
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(t("tools.networkCardDesc"))
                            .size(13.5)
                            .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(t("tools.networkHint"))
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                },
                |ui| {
                    ui.add_enabled_ui(!self.ip_loading && !any_testing, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            &t("tools.networkRetestAll"),
                            BtnKind::Default,
                            BtnSize::Small,
                            Some(Icon::Refresh),
                        )
                        .clicked()
                        {
                            self.refresh_network_all();
                        }
                    });
                },
            );

            ui.add_space(14.0);
            Frame::new()
                .fill(pal.bg_block)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    if self.ip_loading {
                        ui.label(
                            RichText::new("正在查询出口 IP…")
                                .size(13.0)
                                .color(pal.text_muted),
                        );
                    } else if let Some(ref info) = self.ip_info {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let flag = info
                                .country_code
                                .as_deref()
                                .map(country_flag)
                                .unwrap_or_default();
                            if !flag.is_empty() {
                                ui.label(RichText::new(flag).size(20.0));
                            }
                            ui.label(strong(&info.ip, 18.0).monospace().color(pal.text_primary));
                            if tiny_icon_button(ui, pal, Icon::Copy, "复制 IP").clicked() {
                                match copy_to_clipboard(&info.ip) {
                                    Ok(()) => toast("success", "IP 已复制"),
                                    Err(e) => toast("error", e),
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 14.0;
                            let mut loc_parts: Vec<&str> = Vec::new();
                            for cand in [
                                info.country.as_deref().or(info.country_code.as_deref()),
                                info.region.as_deref(),
                                info.city.as_deref(),
                            ]
                            .into_iter()
                            .flatten()
                            {
                                if !cand.is_empty() && !loc_parts.contains(&cand) {
                                    loc_parts.push(cand);
                                }
                            }
                            if !loc_parts.is_empty() {
                                ui.label(
                                    RichText::new(loc_parts.join(" · "))
                                        .size(12.0)
                                        .color(pal.text_secondary),
                                );
                            }
                            if let Some(ref org) = info.org {
                                ui.label(
                                    RichText::new(org).size(12.0).color(pal.text_secondary),
                                );
                            }
                            if let Some(ref tz) = info.timezone {
                                ui.label(RichText::new(tz).size(12.0).color(pal.text_secondary));
                            }
                            ui.label(
                                RichText::new(t_fmt(
                                    "tools.networkIpSource",
                                    &[("source", info.source.as_str())],
                                ))
                                .size(12.0)
                                .color(pal.text_muted),
                            );
                        });
                    } else if let Some(ref err) = self.ip_error {
                        ui.label(RichText::new(err).size(12.0).color(pal.danger));
                    } else {
                        ui.label(
                            RichText::new(t("tools.networkNoIp"))
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    }
                });

            ui.add_space(12.0);
            let mut retest_id: Option<&'static str> = None;
            ui.columns(5, |cols| {
                for (idx, (id, name, host)) in SITE_TARGETS.iter().enumerate() {
                    let ui = &mut cols[idx];
                    let testing = self.site_testing.get(*id).copied().unwrap_or(false);
                    let res = self.site_results.get(*id);

                    let (val_text, val_color, bg_fill) = if testing {
                        ("检测中…".to_string(), pal.text_muted, Color32::TRANSPARENT)
                    } else if let Some(r) = res {
                        if r.ok {
                            let ms = r.latency_ms.unwrap_or(0);
                            let col = if ms < 500 {
                                pal.success
                            } else if ms < 1500 {
                                pal.warning
                            } else {
                                pal.danger
                            };
                            (format!("{ms} ms"), col, Color32::TRANSPARENT)
                        } else {
                            (
                                t("tools.networkUnreachable"),
                                pal.danger,
                                Color32::from_rgba_unmultiplied(
                                    pal.danger.r(),
                                    pal.danger.g(),
                                    pal.danger.b(),
                                    16,
                                ),
                            )
                        }
                    } else {
                        ("-".to_string(), pal.text_muted, Color32::TRANSPARENT)
                    };

                    let hover = res
                        .and_then(|r| r.error.clone())
                        .unwrap_or_else(|| t_fmt("tools.networkRetestSite", &[("host", host)]));

                    let tile_id = ui.make_persistent_id(("site_tile", *id));
                    let was_hovered = !testing
                        && ui.ctx().read_response(tile_id).is_some_and(|r| r.hovered());
                    let border_col = if was_hovered { pal.primary } else { pal.border };

                    let frame_resp = Frame::new()
                        .fill(bg_fill)
                        .stroke(Stroke::new(1.0, border_col))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(8, 12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                let (icon_r, _) =
                                    ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                                paint_site_badge(ui.painter(), icon_r, id, pal);
                                ui.add_space(4.0);
                                ui.label(strong(*name, 13.0).color(pal.text_primary));
                                ui.label(RichText::new(*host).size(11.0).color(pal.text_muted));
                                ui.add_space(4.0);
                                ui.label(strong(&val_text, 14.0).color(val_color));
                                if !testing {
                                    if let Some(status) = res.and_then(|r| r.status) {
                                        ui.label(
                                            RichText::new(format!("HTTP {status}"))
                                                .size(11.0)
                                                .color(pal.text_muted),
                                        );
                                    } else {
                                        ui.label(RichText::new(" ").size(11.0));
                                    }
                                } else {
                                    ui.label(RichText::new(" ").size(11.0));
                                }
                            });
                        })
                        .response;

                    let click_resp = ui
                        .interact(frame_resp.rect, tile_id, Sense::click())
                        .on_hover_text(hover);
                    if click_resp.hovered() {
                        ui.ctx().set_cursor_icon(if testing {
                            egui::CursorIcon::Progress
                        } else {
                            egui::CursorIcon::PointingHand
                        });
                    }
                    if !testing && click_resp.clicked() {
                        retest_id = Some(*id);
                    }
                }
            });
            if let Some(id) = retest_id {
                self.test_one_site(id);
            }
        });
    }
}

fn tool_row_header(
    ui: &mut egui::Ui,
    right_reserve: f32,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    let total_w = ui.available_width();
    let left_w = (total_w - right_reserve - 16.0).max(220.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_min_width(left_w);
            ui.set_max_width(left_w);
            left(ui);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            right(ui);
        });
    });
}

fn tool_title_bar(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    icon: Icon,
    title: &str,
    extra: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        paint_icon(ui.painter(), ir, icon, pal.primary);
        ui.label(strong(title, 15.5).color(pal.text_primary));
        extra(ui);
    });
}

fn subtle_divider(ui: &mut egui::Ui, pal: &ThemePalette) {
    let avail = ui.available_width().max(20.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(avail, 1.0), Sense::hover());
    ui.painter()
        .line_segment([r.left_center(), r.right_center()], Stroke::new(1.0, pal.border));
}

fn paint_status_circle(painter: &egui::Painter, center: Pos2, applied: bool, pal: &ThemePalette) {
    if applied {
        painter.circle_filled(center, 7.0, pal.success);
        painter.add(Shape::line(
            vec![
                center + vec2(-3.2, 0.2),
                center + vec2(-0.8, 2.8),
                center + vec2(3.4, -2.4),
            ],
            Stroke::new(1.6, Color32::WHITE),
        ));
    } else {
        painter.circle_stroke(center, 6.5, Stroke::new(1.4, pal.text_muted));
        painter.line_segment(
            [center + vec2(-3.0, 0.0), center + vec2(3.0, 0.0)],
            Stroke::new(1.4, pal.text_muted),
        );
    }
}

fn tiny_icon_button(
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
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(13.0));
        paint_icon(ui.painter(), icon_rect, icon, col);
    }
    resp.on_hover_text(tooltip)
}

fn credits_stat_box(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    value: &str,
    value_color: Color32,
) {
    Frame::new()
        .fill(pal.bg_block)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(label).size(12.0).color(pal.text_muted));
            ui.add_space(4.0);
            ui.label(strong(value, 14.5).monospace().color(value_color));
        });
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(30)
}

pub(crate) fn solid_danger_button(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    size: BtnSize,
    icon: Option<Icon>,
    enabled: bool,
) -> egui::Response {
    let (height, pad_x, font_sz, radius) = match size {
        BtnSize::Small => (24.0, 7.0, 12.5, 6),
        BtnSize::Middle => (32.0, 15.0, 14.0, 8),
        BtnSize::Large => (40.0, 15.0, 15.5, 8),
    };
    let icon_sz = match size {
        BtnSize::Small => 12.0,
        BtnSize::Middle => 14.0,
        BtnSize::Large => 15.0,
    };
    let gap = if icon.is_some() && !label.is_empty() {
        6.0
    } else {
        0.0
    };
    let font = FontId::proportional(font_sz);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE);
    let content_w = if icon.is_some() {
        icon_sz + gap + measure.size().x
    } else {
        measure.size().x
    };
    let w = (pad_x * 2.0 + content_w).max(height);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let (fill, fg) = if !enabled {
            (pal.bg_block, pal.text_disabled)
        } else if resp.hovered() {
            (
                Color32::from_rgb(
                    pal.danger.r().saturating_add(16),
                    pal.danger.g().saturating_add(20),
                    pal.danger.b().saturating_add(20),
                ),
                Color32::WHITE,
            )
        } else {
            (pal.danger, Color32::WHITE)
        };
        let stroke = if enabled {
            Stroke::new(1.0, fill)
        } else {
            Stroke::new(1.0, pal.border)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(radius),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        let mut cur_x = rect.center().x - content_w * 0.5;
        if let Some(ic) = icon {
            let ir = Rect::from_min_size(
                pos2(cur_x, rect.center().y - icon_sz * 0.5),
                Vec2::splat(icon_sz),
            );
            paint_icon(ui.painter(), ir, ic, fg);
            cur_x += icon_sz + gap;
        }
        if !label.is_empty() {
            let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
            ui.painter().galley(
                pos2(cur_x, rect.center().y - galley.size().y * 0.5),
                galley,
                fg,
            );
        }
    }
    resp
}

fn ant_alert(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    color: Color32,
    icon: Icon,
    message: &str,
    description: Option<&str>,
) {
    let bg = Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        if pal.is_dark { 28 } else { 20 },
    );
    let stroke = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 88);
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint_icon(ui.painter(), ir, icon, color);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    if description.is_some() {
                        ui.label(strong(message, 13.5).color(pal.text_primary));
                    } else {
                        ui.label(RichText::new(message).size(13.0).color(pal.text_primary));
                    }
                    if let Some(desc) = description {
                        ui.label(RichText::new(desc).size(12.5).color(pal.text_secondary));
                    }
                });
            });
        });
}

fn version_change_box(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    from: &str,
    to: &str,
    tag: Option<(&str, TagColor)>,
) {
    Frame::new()
        .fill(pal.bg_block)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(strong(label, 13.0).color(pal.text_primary));
                ui.label(
                    RichText::new(from)
                        .monospace()
                        .size(14.0)
                        .strikethrough()
                        .color(pal.text_muted),
                );
                ui.label(RichText::new("→").color(pal.text_muted));
                ui.label(strong(to, 14.0).monospace().color(pal.primary));
                if let Some((t_lbl, tc)) = tag {
                    ant_tag(ui, pal, t_lbl, tc);
                }
            });
        });
}

fn paint_site_badge(painter: &egui::Painter, rect: Rect, id: &str, pal: &ThemePalette) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;
    match id {
        "github" => {
            let bg = if pal.is_dark {
                Color32::from_rgb(0xf0, 0xf6, 0xfc)
            } else {
                Color32::from_rgb(0x1f, 0x23, 0x28)
            };
            let fg = if pal.is_dark {
                Color32::from_rgb(0x1f, 0x23, 0x28)
            } else {
                Color32::WHITE
            };
            painter.circle_filled(c, r, bg);
            painter.circle_filled(c + vec2(0.0, 2.0), r * 0.45, fg);
            painter.add(Shape::convex_polygon(
                vec![c + vec2(-5.5, -2.0), c + vec2(-4.5, -7.5), c + vec2(-1.0, -4.5)],
                fg,
                Stroke::NONE,
            ));
            painter.add(Shape::convex_polygon(
                vec![c + vec2(5.5, -2.0), c + vec2(4.5, -7.5), c + vec2(1.0, -4.5)],
                fg,
                Stroke::NONE,
            ));
        }
        "google" => {
            let bg = if pal.is_dark {
                Color32::from_rgb(0x28, 0x2c, 0x34)
            } else {
                Color32::from_rgb(0xf3, 0xf4, 0xf6)
            };
            painter.circle_filled(c, r, bg);
            painter.text(
                c,
                Align2::CENTER_CENTER,
                "G",
                FontId::new(16.0, egui::FontFamily::Name("bold".into())),
                Color32::from_rgb(0x42, 0x85, 0xf4),
            );
        }
        "youtube" => {
            let yt_rect = Rect::from_center_size(c, vec2(r * 2.0, r * 1.42));
            painter.rect_filled(
                yt_rect,
                CornerRadius::same(6),
                Color32::from_rgb(0xff, 0x00, 0x00),
            );
            painter.add(Shape::convex_polygon(
                vec![
                    c + vec2(-3.5, -4.5),
                    c + vec2(5.0, 0.0),
                    c + vec2(-3.5, 4.5),
                ],
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
        "kiro" => {
            let k_rect = Rect::from_center_size(c, Vec2::splat(r * 1.85));
            painter.rect_filled(
                k_rect,
                CornerRadius::same(7),
                Color32::from_rgb(0x7c, 0x3a, 0xed),
            );
            painter.circle_filled(c + vec2(0.0, -1.0), r * 0.48, Color32::WHITE);
            painter.circle_filled(
                c + vec2(-2.2, -1.5),
                1.5,
                Color32::from_rgb(0x7c, 0x3a, 0xed),
            );
            painter.circle_filled(
                c + vec2(2.2, -1.5),
                1.5,
                Color32::from_rgb(0x7c, 0x3a, 0xed),
            );
        }
        _ => {
            // amazon
            let bg = if pal.is_dark {
                Color32::from_rgb(0x23, 0x2f, 0x3e)
            } else {
                Color32::from_rgb(0x11, 0x18, 0x27)
            };
            painter.circle_filled(c, r, bg);
            painter.text(
                c + vec2(0.0, -1.5),
                Align2::CENTER_CENTER,
                "a",
                FontId::new(15.0, egui::FontFamily::Name("bold".into())),
                Color32::WHITE,
            );
            painter.add(Shape::line(
                vec![
                    c + vec2(-6.0, 5.5),
                    c + vec2(0.0, 8.0),
                    c + vec2(6.0, 5.5),
                ],
                Stroke::new(1.8, Color32::from_rgb(0xff, 0x99, 0x00)),
            ));
        }
    }
}

fn machine_field_value<'a>(snap: &'a MachineIdSnapshot, field: &str) -> Option<&'a str> {
    match field {
        "machineId" => snap.machine_id.as_deref(),
        "devDeviceId" => snap.dev_device_id.as_deref(),
        "sqmId" => snap.sqm_id.as_deref(),
        "machineIdFile" => snap.machine_id_file.as_deref(),
        "serviceMachineId" => snap.service_machine_id.as_deref(),
        "sharedDeviceId" => snap.shared_device_id.as_deref(),
        _ => None,
    }
}

fn reveal_or_parent(path: &Path, notify_missing: bool) {
    if path.exists() {
        reveal_exported(path);
        return;
    }
    if let Some(parent) = path.parent() {
        if parent.exists() {
            let _ = open::that_detached(parent);
            if notify_missing {
                toast("info", "该文件还不存在，已打开它所在的目录");
            }
            return;
        }
    }
    toast("error", "目录不存在，无法打开");
}

fn country_flag(code: &str) -> String {
    let bytes = code.trim().as_bytes();
    if bytes.len() != 2 || !bytes.iter().all(|b| b.is_ascii_alphabetic()) {
        return String::new();
    }
    bytes
        .iter()
        .filter_map(|&b| char::from_u32(0x1F1E6 + (b.to_ascii_uppercase() - b'A') as u32))
        .collect()
}
