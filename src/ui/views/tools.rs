use crate::events::{repaint, toast, AppEvent};
use crate::export::{export_to_xlsx, reveal_exported};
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
use crate::tools::network_check::{get_ip_info, test_site};
use crate::types::{
    normalize_retry_statuses, IpInfo, MachineIdActionResult, MachineIdSnapshot, MachineIdStatus,
    OutboundDomainEntry, OutboundRequestEvent, ShellAutoApproveStatus, SiteTestResult, XlsxColumn,
    XlsxSheet, DEFAULT_AWS_SDK_VERSION, DEFAULT_KIRO_IDE_VERSION, KIRO_SDK_VERSIONS_JSON,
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

pub struct ToolsViewState {
    initialized: bool,
    tx: Sender<ToolsMsg>,
    rx: Receiver<ToolsMsg>,

    // Shell auto-approve
    shell_status: Option<ShellAutoApproveStatus>,
    shell_loading: bool,
    shell_busy: bool,
    shell_confirm_open: bool,

    // Gateway retry drafts
    max_attempts_draft: u32,
    retry_delay_draft: u64,
    last_synced_attempts: u32,
    last_synced_delay: u64,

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
}

impl Default for ToolsViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let settings = get_settings();
        Self {
            initialized: false,
            tx,
            rx,
            shell_status: None,
            shell_loading: false,
            shell_busy: false,
            shell_confirm_open: false,
            max_attempts_draft: settings.gateway_retry_max_attempts,
            retry_delay_draft: settings.gateway_retry_delay_ms,
            last_synced_attempts: settings.gateway_retry_max_attempts,
            last_synced_delay: settings.gateway_retry_delay_ms,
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
        }
    }
}

impl ToolsViewState {
    pub fn on_event(&mut self, _event: &AppEvent) {}

    fn ensure_init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.refresh_shell(false);
        self.refresh_machine_id(false);
        self.refresh_outbound();
        self.refresh_network_all();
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
                                toast("success", "已重新检测权限配置");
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
                                toast("success", "已开启，Kiro 会立即生效，无需重启");
                            } else if had_backup {
                                toast("success", "已关闭并还原开启前的配置");
                            } else {
                                toast("success", "已关闭，已移除本应用写入的放行项");
                            }
                        }
                        Err(e) => toast("error", format!("操作失败：{e}")),
                    }
                }
                ToolsMsg::MachineStatus { status, notify } => {
                    self.machine_loading = false;
                    self.machine_status = Some(status);
                    if notify {
                        toast("success", "已重新读取机器码");
                    }
                }
                ToolsMsg::MachineAction { res, done_label } => {
                    self.machine_busy = None;
                    match res {
                        Ok(action_res) => {
                            self.machine_status = Some(action_res.status);
                            let ide = if action_res.ide_closed {
                                if action_res.ide_restarted {
                                    "，Kiro IDE 已重启"
                                } else {
                                    "，Kiro IDE 已关闭，请手动打开"
                                }
                            } else {
                                "，下次启动 Kiro IDE 时生效"
                            };
                            if action_res.warnings.is_empty() {
                                toast("success", format!("{done_label}{ide}"));
                            } else {
                                toast(
                                    "warn",
                                    format!(
                                        "{done_label}{ide}；部分位置未写入：{}",
                                        action_res.warnings.join("；")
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
                done_label: "机器码已重置",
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
                done_label: "已恢复原始机器码",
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
        self.ensure_init();
        self.drain_messages();

        if self.outbound_last_poll.elapsed() >= Duration::from_secs(2) {
            self.refresh_outbound();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(2));

        self.show_shell_auto_approve_card(ui, shared);
        ui.add_space(16.0);
        self.show_gateway_retry_card(ui, shared);
        ui.add_space(16.0);
        self.show_machine_id_card(ui, shared);
        ui.add_space(16.0);
        self.show_kiro_version_card(ui, shared);
        ui.add_space(16.0);
        self.show_outbound_domains_card(ui, shared);
        ui.add_space(16.0);
        self.show_network_check_card(ui, shared);

        self.show_shell_confirm_modal(ui.ctx(), shared);
        self.show_machine_confirm_modals(ui.ctx(), shared);
        self.show_kiro_version_modals(ui.ctx(), shared);
        self.show_outbound_detail_modal(ui.ctx(), shared);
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
                        "自动同意 AI 操作（命令 / 文件 / 网络）",
                        |ui| {
                            let (lbl, tc) = if enabled {
                                ("已开启", TagColor::Success)
                            } else if partial {
                                ("部分生效", TagColor::Warning)
                            } else {
                                ("未开启", TagColor::Default)
                            };
                            ant_tag(ui, pal, lbl, tc);
                        },
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "开启后 Kiro 执行终端命令、读写文件、发起网络请求与网络搜索都不再逐条弹出确认框，直接放行。",
                        )
                        .size(13.5)
                        .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Kiro 不同版本用了两套机制，本工具同时写入以覆盖两者：0.x 走 IDE 设置 kiroAgent.trustedCommands（加入通配项 *，并临时清空优先级更高的 commandDenylist，仅对终端命令生效）；1.0+ 走 permissions.yaml（追加不带 match 的 shell / fs_read / fs_write / web_fetch / web_search allow 规则）。你原有的配置会被完整备份，关闭开关即还原。",
                        )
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
                    "存在优先级更高的拒绝规则，命令仍可能被拦下",
                    detail,
                );
            } else if external_allow {
                ui.add_space(12.0);
                ant_alert(
                    ui,
                    pal,
                    pal.info,
                    Icon::Info,
                    "检测到你自己已配置了放行规则（shell、文件读写、网络请求与搜索均为不带 match 的 allow），这些操作本来就不会弹窗。这些规则不属于本应用，关闭开关时不会改动它们。",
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
                                        ant_tag(ui, pal, "不可用", TagColor::Default);
                                    } else if target.applied {
                                        ant_tag(ui, pal, "已生效", TagColor::Success);
                                    } else {
                                        ant_tag(ui, pal, "未写入", TagColor::Default);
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
                    RichText::new("修改后 Kiro 立即生效，无需重启")
                        .size(12.0)
                        .color(pal.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!self.shell_loading, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "重新检测",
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
            "开启前请确认风险",
            560.0,
            &mut open,
            |ui| {
                ui.label(
                    RichText::new(
                        "开启后，Kiro 执行终端命令、读写文件、发起网络请求与网络搜索都不再需要你逐条确认。",
                    )
                    .size(13.5),
                );
                ui.add_space(10.0);
                ant_alert(
                    ui,
                    pal,
                    pal.danger,
                    Icon::AlertTriangle,
                    "这等于把终端、文件系统和网络访问都交给 AI",
                    Some(
                        "包括 rm -rf、del、Remove-Item 等破坏性命令，以及任意文件的读写、任意网址的请求都会直接执行，并且开启期间会临时清空你的命令拒绝名单。若 AI 被网页等外部内容里的指令误导，也没有人工关卡。",
                    ),
                );
                ui.add_space(10.0);
                for line in [
                    "• 写入 Kiro IDE 设置的 kiroAgent.trustedCommands 与 ~/.kiro/settings/permissions.yaml（放行 shell、文件读写、网络请求与搜索），均为追加方式，你原有条目保持不变。",
                    "• 开启前的原值会被完整备份，关闭开关时原样还原（原本没有的键或文件会被删除）。",
                    "• Kiro 实时读取设置并监听权限文件，无需重启。",
                    "• 建议只在自己信任的项目里临时开启，用完及时关闭。",
                ] {
                    ui.label(RichText::new(line).size(12.5).color(pal.text_muted));
                    ui.add_space(2.0);
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(
                            ui,
                            pal,
                            if self.shell_busy {
                                "开启中…"
                            } else {
                                "我已了解风险，仍要开启"
                            },
                            BtnSize::Middle,
                            Some(Icon::Check),
                            !self.shell_busy,
                        )
                        .clicked()
                        {
                            confirm_req = true;
                        }
                        ui.add_enabled_ui(!self.shell_busy, |ui| {
                            if ant_button(ui, pal, "取消", BtnKind::Default, BtnSize::Middle, None)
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

    fn show_gateway_retry_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let settings = get_settings();
        if settings.gateway_retry_max_attempts != self.last_synced_attempts {
            self.max_attempts_draft = settings.gateway_retry_max_attempts;
            self.last_synced_attempts = settings.gateway_retry_max_attempts;
        }
        if settings.gateway_retry_delay_ms != self.last_synced_delay {
            self.retry_delay_draft = settings.gateway_retry_delay_ms;
            self.last_synced_delay = settings.gateway_retry_delay_ms;
        }

        let auto_retry = settings.gateway_auto_retry_throttle;
        let selected = normalize_retry_statuses(&settings.gateway_retry_statuses);

        section_card(ui, pal, |ui| {
            let mut next = auto_retry;
            let mut switch_changed = false;

            tool_row_header(
                ui,
                56.0,
                |ui| {
                    tool_title_bar(ui, pal, Icon::Zap, "网关错误自动续接", |ui| {
                        let (lbl, tc) = if auto_retry {
                            ("已开启", TagColor::Success)
                        } else {
                            ("未开启", TagColor::Default)
                        };
                        ant_tag(ui, pal, lbl, tc);
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "开启后 API Key 网关遇到 Kiro 限流会自己等待并重发，对话不会中断，无需手动点继续。",
                        )
                        .size(13.5)
                        .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Kiro 风控限流时会返回 Too many requests, please wait before trying again，IDE 收到后就中断当前回答。网关在把响应交给 IDE 之前拦下这类错误，用同一个 API Key 重发，不会替换成别的 Key，额度消耗仍然记在当前 Key 上。本周期额度已用尽的情况不会重试，会直接透传让你及时发现。",
                        )
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                },
                |ui| {
                    if ant_switch(ui, pal, &mut next).changed() {
                        switch_changed = true;
                    }
                },
            );

            if switch_changed {
                let mut patch = serde_json::Map::new();
                patch.insert("gatewayAutoRetryThrottle".into(), Value::Bool(next));
                if next && selected.is_empty() {
                    patch.insert(
                        "gatewayRetryStatuses".into(),
                        json!(RECOMMENDED_RETRY_STATUSES),
                    );
                }
                set_settings(Value::Object(patch));
                shared.push(UiAction::ApplyThemeSettings);
                toast(
                    "success",
                    if next {
                        "已开启：命中所选错误时网关会自动重试，不会更换 Key"
                    } else {
                        "已关闭：错误会直接透传给 Kiro IDE"
                    },
                );
            }

            ui.add_space(14.0);
            subtle_divider(ui, pal);
            ui.add_space(12.0);

            ui.add_enabled_ui(auto_retry, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(strong("最多重试", 13.0));
                    let resp_att = ant_number_box(
                        ui,
                        pal,
                        72.0,
                        egui::DragValue::new(&mut self.max_attempts_draft)
                            .range(1..=100)
                            .speed(0.2),
                    );
                    if resp_att.changed() || resp_att.lost_focus() {
                        let clamped = self.max_attempts_draft.clamp(1, 100);
                        self.max_attempts_draft = clamped;
                        if clamped != settings.gateway_retry_max_attempts {
                            self.last_synced_attempts = clamped;
                            set_settings(json!({ "gatewayRetryMaxAttempts": clamped }));
                            shared.push(UiAction::ApplyThemeSettings);
                        }
                    }
                    ui.label(RichText::new("次").size(12.0).color(pal.text_muted));

                    let (div_r, _) =
                        ui.allocate_exact_size(Vec2::new(1.0, 14.0), Sense::hover());
                    ui.painter().line_segment(
                        [div_r.center_top(), div_r.center_bottom()],
                        Stroke::new(1.0, pal.border),
                    );

                    ui.label(strong("间隔", 13.0));
                    let resp_delay = ant_number_box(
                        ui,
                        pal,
                        86.0,
                        egui::DragValue::new(&mut self.retry_delay_draft)
                            .range(0..=60_000)
                            .speed(10.0),
                    );
                    if resp_delay.changed() || resp_delay.lost_focus() {
                        let clamped = self.retry_delay_draft.clamp(0, 60_000);
                        self.retry_delay_draft = clamped;
                        if clamped != settings.gateway_retry_delay_ms {
                            self.last_synced_delay = clamped;
                            set_settings(json!({ "gatewayRetryDelayMs": clamped }));
                            shared.push(UiAction::ApplyThemeSettings);
                        }
                    }
                    ui.label(RichText::new("ms").size(12.0).color(pal.text_muted));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                            set_settings(
                                json!({ "gatewayRetryStatuses": RECOMMENDED_RETRY_STATUSES }),
                            );
                            shared.push(UiAction::ApplyThemeSettings);
                            toast("success", "已恢复为推荐的状态码");
                        }
                    });
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(strong("遇到哪些错误时自动重试", 13.0));
                    ui.label(
                        RichText::new(format!("已选 {} 项", selected.len()))
                            .size(12.0)
                            .color(pal.text_muted),
                    );
                });
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    for opt in RETRYABLE_STATUS_OPTIONS {
                        let is_on = selected.contains(&opt.status);
                        let resp =
                            retry_status_chip(ui, pal, opt.status, opt.label, is_on, auto_retry)
                                .on_hover_text(opt.desc);
                        if resp.clicked() {
                            let mut next = selected.clone();
                            if is_on {
                                next.retain(|&s| s != opt.status);
                            } else {
                                next.push(opt.status);
                            }
                            let normalized = normalize_retry_statuses(&next);
                            set_settings(json!({ "gatewayRetryStatuses": normalized }));
                            shared.push(UiAction::ApplyThemeSettings);
                        }
                    }
                });
            });
        });
    }

    fn show_machine_id_card(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        let pal = shared.palette;
        let status = self.machine_status.clone();
        let backup = status.as_ref().and_then(|s| s.backup.as_ref());
        let busy = self.machine_busy.is_some();

        section_card(ui, pal, |ui| {
            ui.horizontal_wrapped(|ui| {
                tool_title_bar(ui, pal, Icon::Sliders, "机器码重置与恢复", |ui| {
                    match (&status, backup) {
                        (None, _) => {
                            ant_tag(ui, pal, "读取中", TagColor::Default);
                        }
                        (Some(_), None) => {
                            ant_tag(ui, pal, "未备份", TagColor::Default);
                        }
                        (Some(st), Some(_)) if st.matches_backup => {
                            ant_tag(ui, pal, "原始机器码", TagColor::Success);
                        }
                        (Some(_), Some(_)) => {
                            ant_tag(ui, pal, "已重置", TagColor::Processing);
                        }
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let kiro_missing = status.as_ref().is_some_and(|s| s.kiro_missing);
                    if solid_danger_button(
                        ui,
                        pal,
                        if self.machine_busy == Some("reset") {
                            "重置中…"
                        } else {
                            "重置机器码"
                        },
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
                        if ant_button(
                            ui,
                            pal,
                            if self.machine_busy == Some("restore") {
                                "恢复中…"
                            } else {
                                "恢复原始"
                            },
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
                            "重新读取",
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
                Some(b) => format!("原始备份：{}", format_full_datetime(Some(b.saved_at))),
                None => "暂无备份，首次重置前会自动备份".to_string(),
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new("为 Kiro IDE 生成一整套新的设备标识，或写回备份的原始机器码。")
                        .size(13.5)
                        .color(pal.text_primary),
                );
                ui.label(RichText::new(backup_note).size(12.0).color(pal.text_muted));
            });

            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Kiro 的设备标识分散在 storage.json、machineid 文件、state.vscdb 与 Microsoft DeveloperTools 的共享 deviceid 四处，只改一处 IDE 启动时会从别处读回来，所以这里一起改。共享 deviceid 同时被 VS Code 等工具使用，重置后它们的设备标识也会跟着变。IDE 退出时会把内存里的值写回磁盘，因此写入前会先关闭正在运行的 Kiro IDE。",
                )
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
                    "没有找到 Kiro 数据目录，请先安装并启动一次 Kiro IDE",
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
            "重置 Kiro 机器码？",
            460.0,
            &mut open_reset,
            |ui| {
                let msg = if has_backup {
                    "将生成一整套新的设备标识，原始备份保持不变，可随时恢复。Kiro IDE 正在运行时会先关闭它，写入后再重新打开。"
                } else {
                    "将生成一整套新的设备标识。首次重置前会自动备份当前机器码，之后可随时恢复。Kiro IDE 正在运行时会先关闭它，写入后再重新打开。"
                };
                ui.label(msg);
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if solid_danger_button(ui, pal, "重置", BtnSize::Middle, None, true)
                            .clicked()
                        {
                            reset_go = true;
                        }
                        if ant_button(ui, pal, "取消", BtnKind::Default, BtnSize::Middle, None)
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
                "恢复原始机器码？",
                460.0,
                &mut open_restore,
                |ui| {
                    ui.label(format!(
                        "将写回 {} 备份的机器码。Kiro IDE 正在运行时会先关闭它，写入后再重新打开。",
                        format_full_datetime(Some(saved_at))
                    ));
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ant_button(
                                ui,
                                pal,
                                "恢复",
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
                                "取消",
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
                    tool_title_bar(ui, pal, Icon::Shield, "Kiro UA 请求头版本号", |_| {});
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
                    tool_title_bar(ui, pal, Icon::Globe, "出站域名统计", |ui| {
                        ant_tag(
                            ui,
                            pal,
                            &format!("{total_hosts} 个域名"),
                            TagColor::Processing,
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "记录本应用对外访问过的所有域名，按完整主机名去重。涵盖账号 / 密钥的令牌刷新、积分与用量查询、在线登录、对话转发，以及内置浏览器打开的页面（如 Stripe 账单、Kiro 官网后台）。",
                        )
                        .size(13.5)
                        .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "只要本应用对外发起请求、或内置浏览器打开某个页面，其目标域名就会登记在这里（含二 / 三 / 四级子域各自去重）。只记录域名、地址与时间，不记录请求内容与查询参数；统计保存在内存中，重启应用后清零。",
                        )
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
                            "清空",
                            BtnKind::Danger,
                            BtnSize::Small,
                            Some(Icon::Trash),
                        )
                        .clicked()
                        {
                            clear_outbound_domains();
                            self.outbound_domains.clear();
                            self.outbound_events.clear();
                            toast("success", "已清空出站域名统计");
                        }
                    });
                    ui.add_enabled_ui(total_requests > 0, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "明细",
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
                    RichText::new("暂无出站记录。应用对外发起请求或内置浏览器打开页面后就会显示在这里。")
                        .size(12.0)
                        .color(pal.text_muted),
                );
            } else {
                ui.label(
                    RichText::new(format!(
                        "共 {total_hosts} 个域名、{total_requests} 次出站请求"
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
            Some(h) => format!("出站明细 · {h}"),
            None => "出站明细 · 全部域名".to_string(),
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
                ui.label(
                    RichText::new(format!(
                        "共 {} 条记录（最近在前，点击地址可复制）",
                        self.outbound_events.len()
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
                                RichText::new("没有明细记录。")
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
                                            Ok(()) => toast("success", "地址已复制"),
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
                                "下载明细",
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Download),
                            )
                            .clicked()
                            {
                                let sheet = XlsxSheet {
                                    name: "出站明细".to_string(),
                                    columns: vec![
                                        XlsxColumn {
                                            title: "时间".to_string(),
                                            width: Some(22.0),
                                            format: Some("datetime".to_string()),
                                            decimals: None,
                                        },
                                        XlsxColumn {
                                            title: "域名".to_string(),
                                            width: Some(34.0),
                                            format: None,
                                            decimals: None,
                                        },
                                        XlsxColumn {
                                            title: "完整地址".to_string(),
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
                                            toast("success", "明细已导出");
                                        }
                                        Ok(_) => {}
                                        Err(e) => toast("error", format!("导出失败：{e}")),
                                    }
                                });
                            }
                        });
                        if ant_button(ui, pal, "关闭", BtnKind::Default, BtnSize::Middle, None)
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
                    tool_title_bar(ui, pal, Icon::Globe, "网络检测", |_| {});
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("查看当前出口 IP，并测试常用网站的连通性与延迟。")
                            .size(13.5)
                            .color(pal.text_primary),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "请求走设置里的网络代理（未配置时使用系统环境变量代理），结果反映的是本应用与 Kiro 请求实际经过的出口。延迟为发起请求到收到响应头的耗时，包含 DNS、TCP 与 TLS 握手；收到任何 HTTP 响应都算连通。",
                        )
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                },
                |ui| {
                    ui.add_enabled_ui(!self.ip_loading && !any_testing, |ui| {
                        if ant_button(
                            ui,
                            pal,
                            "全部重测",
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
                                RichText::new(format!("来源 {}", info.source))
                                    .size(12.0)
                                    .color(pal.text_muted),
                            );
                        });
                    } else if let Some(ref err) = self.ip_error {
                        ui.label(RichText::new(err).size(12.0).color(pal.danger));
                    } else {
                        ui.label(
                            RichText::new("还没有查询出口 IP")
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
                                "不可达".to_string(),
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
                        .unwrap_or_else(|| format!("点击重新测试 {host}"));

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

fn ant_number_box(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    width: f32,
    drag: egui::DragValue<'_>,
) -> egui::Response {
    let frame_resp = Frame::new()
        .fill(pal.bg_input)
        .stroke(Stroke::new(1.0, pal.border_control))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(width - 12.0, 20.0));
            ui.set_max_size(Vec2::new(width - 12.0, 20.0));
            ui.spacing_mut().interact_size.y = 20.0;
            ui.visuals_mut().widgets.inactive.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.hovered.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
            ui.visuals_mut().widgets.active.bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.active.weak_bg_fill = Color32::TRANSPARENT;
            ui.visuals_mut().widgets.active.bg_stroke = Stroke::NONE;
            ui.centered_and_justified(|ui| ui.add_sized([width - 12.0, 20.0], drag))
                .inner
        });
    frame_resp.inner
}

fn retry_status_chip(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    status: u16,
    label: &str,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let code_str = status.to_string();
    let code_font = FontId::new(16.0, egui::FontFamily::Monospace);
    let label_font = FontId::proportional(11.0);

    let code_col = if !enabled {
        pal.text_disabled
    } else if selected {
        pal.primary
    } else {
        pal.text_primary
    };
    let label_col = if !enabled {
        pal.text_disabled
    } else if selected {
        pal.primary
    } else {
        pal.text_muted
    };

    let code_g = ui
        .painter()
        .layout_no_wrap(code_str, code_font, code_col);
    let label_g = ui
        .painter()
        .layout_no_wrap(label.to_string(), label_font, label_col);

    let text_w = code_g.size().x.max(label_g.size().x);
    let text_h = code_g.size().y + 1.0 + label_g.size().y;
    let check_sz = 14.0;
    let gap = 8.0;
    let pad_x = 10.0;
    let pad_y = 6.0;
    let w = pad_x * 2.0 + text_w + gap + check_sz;
    let h = pad_y * 2.0 + text_h.max(check_sz);

    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    if ui.is_rect_visible(rect) {
        let (fill, border) = if selected {
            (
                Color32::from_rgba_unmultiplied(
                    pal.primary.r(),
                    pal.primary.g(),
                    pal.primary.b(),
                    if pal.is_dark { 42 } else { 28 },
                ),
                pal.primary,
            )
        } else if enabled && resp.hovered() {
            (pal.bg_block, pal.primary)
        } else {
            (pal.bg_block, pal.border)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );

        let tx = rect.min.x + pad_x;
        let ty = rect.min.y + pad_y;
        ui.painter().galley(pos2(tx, ty), code_g.clone(), code_col);
        ui.painter().galley(
            pos2(tx, ty + code_g.size().y + 1.0),
            label_g,
            label_col,
        );

        if selected {
            let cx = rect.max.x - pad_x - check_sz * 0.5;
            let cy = rect.center().y;
            ui.painter()
                .circle_filled(pos2(cx, cy), check_sz * 0.5, pal.primary);
            ui.painter().add(Shape::line(
                vec![
                    pos2(cx - 3.2, cy + 0.2),
                    pos2(cx - 0.8, cy + 2.6),
                    pos2(cx + 3.4, cy - 2.4),
                ],
                Stroke::new(1.6, Color32::WHITE),
            ));
        }
    }
    resp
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
