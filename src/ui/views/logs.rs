use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_file;
use crate::logging::{clear_logs, export_logs, get_log_dir, query_logs};
use crate::runtime::spawn;
use crate::types::{LogCounts, LogEntry, LogQuery, LogQueryResult};
use crate::ui::helpers::{copy_to_clipboard, format_full_datetime, format_log_time};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::UiShared;
use crate::ui::icons::Icon;
use crate::ui::widgets::{
    badge_pill, card_shadow, chip_toggle, danger_btn, modal_window, primary_btn, section_card,
    section_header,
};
use crate::utils::now_ms;
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const TIME_RANGES: [(i64, &str); 5] = [
    (0, "全部时间"),
    (5 * 60_000, "最近 5 分钟"),
    (60 * 60_000, "最近 1 小时"),
    (6 * 60 * 60_000, "最近 6 小时"),
    (24 * 60 * 60_000, "最近 24 小时"),
];

const LIMITS: [usize; 4] = [500, 1000, 5000, 20000];
const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
const ROW_HEIGHT: f32 = 22.0;

enum LogsMsg {
    Cleared,
    Exported(Result<bool, String>),
}

pub struct LogsViewState {
    initialized: bool,
    keyword: String,
    levels: Vec<String>,
    category: String,
    range_ms: i64,
    limit: usize,
    auto_follow: bool,

    result: LogQueryResult,
    pending_refresh: bool,
    last_refresh_at: Instant,

    clear_confirm_open: bool,
    clearing: bool,
    selected_entry: Option<LogEntry>,

    tx: Sender<LogsMsg>,
    rx: Receiver<LogsMsg>,
}

impl Default for LogsViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            initialized: false,
            keyword: String::new(),
            levels: Vec::new(),
            category: String::new(),
            range_ms: 0,
            limit: 1000,
            auto_follow: true,
            result: LogQueryResult {
                entries: Vec::new(),
                matched: 0,
                total: 0,
                counts: LogCounts {
                    debug: 0,
                    info: 0,
                    warn: 0,
                    error: 0,
                },
                categories: Vec::new(),
            },
            pending_refresh: false,
            last_refresh_at: Instant::now() - Duration::from_secs(5),
            clear_confirm_open: false,
            clearing: false,
            selected_entry: None,
            tx,
            rx,
        }
    }
}

impl LogsViewState {
    pub fn on_event(&mut self, event: &AppEvent) {
        if matches!(event, AppEvent::LogAppended(_)) {
            self.pending_refresh = true;
        }
    }

    fn build_query(&self, limit_override: Option<usize>) -> LogQuery {
        let kw = self.keyword.trim();
        let since = if self.range_ms > 0 {
            Some(now_ms() - self.range_ms)
        } else {
            None
        };
        LogQuery {
            keyword: if kw.is_empty() {
                None
            } else {
                Some(kw.to_string())
            },
            levels: if self.levels.is_empty() {
                None
            } else {
                Some(self.levels.clone())
            },
            category: if self.category.is_empty() {
                None
            } else {
                Some(self.category.clone())
            },
            since,
            limit: limit_override.or(Some(self.limit)),
        }
    }

    fn refresh(&mut self) {
        self.result = query_logs(Some(self.build_query(None)));
        self.pending_refresh = false;
        self.last_refresh_at = Instant::now();
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                LogsMsg::Cleared => {
                    self.clearing = false;
                    self.clear_confirm_open = false;
                    self.refresh();
                    toast("success", "日志已清空");
                }
                LogsMsg::Exported(res) => match res {
                    Ok(true) => toast("success", "日志已导出"),
                    Ok(false) => {}
                    Err(e) => toast("error", format!("导出失败：{e}")),
                },
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, shared: &mut UiShared<'_>) {
        if !self.initialized {
            self.initialized = true;
            self.refresh();
        }
        self.drain_messages();
        if self.pending_refresh && self.last_refresh_at.elapsed() >= Duration::from_millis(500) {
            self.refresh();
        }

        let pal = shared.palette;
        let mut filter_changed = false;

        // Toolbar row 1: search + dropdowns + actions
        section_card(ui, pal, |ui| {
            ui.horizontal_wrapped(|ui| {
                let search_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.keyword)
                        .hint_text("按消息、分类搜索…")
                        .desired_width(210.0),
                );
                if search_resp.changed() {
                    filter_changed = true;
                }
                if !self.keyword.is_empty() && ui.small_button("✕").on_hover_text("清除搜索").clicked()
                {
                    self.keyword.clear();
                    filter_changed = true;
                }

                let range_label = TIME_RANGES
                    .iter()
                    .find(|(v, _)| *v == self.range_ms)
                    .map(|(_, l)| *l)
                    .unwrap_or("全部时间");
                egui::ComboBox::from_id_salt("logs_time_range")
                    .selected_text(range_label)
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for (val, label) in TIME_RANGES {
                            if ui.selectable_label(self.range_ms == val, label).clicked() {
                                self.range_ms = val;
                                filter_changed = true;
                            }
                        }
                    });

                let cat_label = if self.category.is_empty() {
                    "全部分类"
                } else {
                    &self.category
                };
                egui::ComboBox::from_id_salt("logs_category")
                    .selected_text(cat_label)
                    .width(140.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(self.category.is_empty(), "全部分类")
                            .clicked()
                        {
                            self.category.clear();
                            filter_changed = true;
                        }
                        let cats = self.result.categories.clone();
                        for c in cats {
                            if ui.selectable_label(self.category == c, &c).clicked() {
                                self.category = c;
                                filter_changed = true;
                            }
                        }
                    });

                let limit_label = if self.limit >= 1000 {
                    format!("{}K 行", self.limit / 1000)
                } else {
                    format!("{} 行", self.limit)
                };
                egui::ComboBox::from_id_salt("logs_limit")
                    .selected_text(limit_label)
                    .width(86.0)
                    .show_ui(ui, |ui| {
                        for n in LIMITS {
                            let lbl = if n >= 1000 {
                                format!("{}K 行", n / 1000)
                            } else {
                                format!("{n} 行")
                            };
                            if ui.selectable_label(self.limit == n, lbl).clicked() {
                                self.limit = n;
                                filter_changed = true;
                            }
                        }
                    });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(danger_btn("清空", pal))
                        .on_hover_text("清空日志")
                        .clicked()
                    {
                        self.clear_confirm_open = true;
                    }
                    if ui
                        .button("打开目录")
                        .on_hover_text("打开日志目录")
                        .clicked()
                    {
                        let dir = get_log_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        if let Err(e) = open::that_detached(&dir) {
                            toast("error", format!("打开日志目录失败：{e}"));
                        }
                    }
                    if ui
                        .button("导出日志")
                        .on_hover_text("下载当前筛选结果")
                        .clicked()
                    {
                        let content = export_logs(Some(self.build_query(Some(20_000))));
                        if content.is_empty() {
                            toast("info", "当前筛选没有日志可导出");
                        } else {
                            let filename = format!("kiro-logs-{}.log", export_stamp());
                            let tx = self.tx.clone();
                            spawn(async move {
                                let res = export_to_file(&content, &filename).await.map(|v| {
                                    v.get("saved").and_then(|b| b.as_bool()).unwrap_or(false)
                                });
                                let _ = tx.send(LogsMsg::Exported(res));
                                repaint();
                            });
                        }
                    }
                    if ui.button("刷新").clicked() {
                        self.refresh();
                    }
                    let follow_btn = if self.auto_follow {
                        primary_btn("跟随最新", pal)
                    } else {
                        egui::Button::new("已暂停跟随")
                    };
                    if ui
                        .add(follow_btn)
                        .on_hover_text(if self.auto_follow {
                            "自动跟随最新日志（点击暂停）"
                        } else {
                            "已关闭自动跟随（点击开启并滚到底部）"
                        })
                        .clicked()
                    {
                        self.auto_follow = !self.auto_follow;
                    }
                });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            // Toolbar row 2: Level chips + meta
            ui.horizontal_wrapped(|ui| {
                if chip_toggle(
                    ui,
                    pal,
                    &format!("全部 {}", self.result.total),
                    self.levels.is_empty(),
                )
                .clicked()
                {
                    self.levels.clear();
                    filter_changed = true;
                }
                for lvl in LEVELS {
                    let (label, count, color) = match lvl {
                        "debug" => ("DEBUG", self.result.counts.debug, pal.text_muted),
                        "info" => ("INFO", self.result.counts.info, pal.info),
                        "warn" => ("WARN", self.result.counts.warn, pal.warning),
                        _ => ("ERROR", self.result.counts.error, pal.danger),
                    };
                    let selected = self.levels.iter().any(|l| l == lvl);
                    let text = format!("{label} {count}");
                    let (fill, stroke, txt_col) = if selected {
                        (
                            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32),
                            Stroke::new(1.0, color),
                            color,
                        )
                    } else {
                        (Color32::TRANSPARENT, Stroke::new(1.0, pal.border), pal.text_primary)
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(text).size(12.0).color(txt_col))
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(14)),
                        )
                        .clicked()
                    {
                        if selected {
                            self.levels.retain(|l| l != lvl);
                        } else {
                            self.levels.push(lvl.to_string());
                        }
                        filter_changed = true;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let extra = if self.result.matched > self.result.entries.len() {
                        "（可调整右上角行数上限）"
                    } else {
                        ""
                    };
                    ui.label(
                        RichText::new(format!(
                            "命中 {} 条，显示最新 {} 条{extra}",
                            self.result.matched,
                            self.result.entries.len()
                        ))
                        .size(12.0)
                        .color(pal.text_muted),
                    );
                });
            });
        });

        if filter_changed {
            self.refresh();
        }

        ui.add_space(10.0);

        // Log terminal area
        let avail_h = (ui.available_height() - 12.0).max(320.0);
        Frame::new()
            .fill(pal.bg_code)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(12))
            .shadow(card_shadow(pal))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    section_header(ui, pal, Icon::Terminal, pal.primary, "实时日志流", "");
                });
                ui.add_space(6.0);
                ui.set_min_width(ui.available_width());
                ui.set_min_height((avail_h - 46.0).max(260.0));

                if self.result.entries.is_empty() {
                    ui.centered_and_justified(|ui| {
                        let empty_msg = if self.result.total > 0 {
                            "当前筛选没有匹配的日志"
                        } else {
                            "暂时还没有日志"
                        };
                        ui.label(RichText::new(empty_msg).color(pal.text_muted));
                    });
                } else {
                    let entries = &self.result.entries;
                    let total_rows = entries.len();
                    let mut clicked_entry: Option<LogEntry> = None;

                    egui::ScrollArea::vertical()
                        .id_salt("logs_scroll_area")
                        .max_height(avail_h - 16.0)
                        .auto_shrink([false, false])
                        .stick_to_bottom(self.auto_follow)
                        .show_rows(ui, ROW_HEIGHT, total_rows, |ui, row_range| {
                            for idx in row_range {
                                let entry = &entries[idx];
                                let lvl_color = match entry.level.as_str() {
                                    "debug" => pal.text_muted,
                                    "info" => pal.info,
                                    "warn" => pal.warning,
                                    "error" => pal.danger,
                                    _ => pal.text_primary,
                                };
                                let resp = ui
                                    .horizontal(|ui| {
                                        ui.set_height(ROW_HEIGHT);
                                        ui.label(RichText::new("●").size(10.0).color(lvl_color));
                                        ui.label(
                                            RichText::new(format_log_time(entry.at))
                                                .monospace()
                                                .size(11.5)
                                                .color(pal.text_muted),
                                        );
                                        ui.add_sized(
                                            [100.0, ROW_HEIGHT],
                                            egui::Label::new(
                                                RichText::new(&entry.category)
                                                    .size(11.5)
                                                    .color(pal.text_muted),
                                            )
                                            .truncate(),
                                        );
                                        let single_line =
                                            entry.message.replace('\n', " ↵ ");
                                        let msg_resp = ui.add(
                                            egui::Label::new(
                                                RichText::new(single_line)
                                                    .monospace()
                                                    .size(12.0)
                                                    .color(lvl_color),
                                            )
                                            .truncate()
                                            .sense(egui::Sense::click()),
                                        );
                                        msg_resp
                                    })
                                    .inner;

                                if resp
                                    .clone()
                                    .on_hover_text(format!(
                                        "{}\n（点击查看完整日志 / 复制）",
                                        entry.message
                                    ))
                                    .clicked()
                                {
                                    clicked_entry = Some(entry.clone());
                                }
                            }
                        });

                    if let Some(entry) = clicked_entry {
                        self.selected_entry = Some(entry);
                    }
                }
            });

        self.show_modals(ui.ctx(), shared);
    }

    fn show_modals(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;

        // Clear confirmation modal
        let mut open_clear = self.clear_confirm_open;
        let mut clear_go = false;
        modal_window(
            ctx,
            "logs_clear_confirm",
            "清空系统日志",
            420.0,
            &mut open_clear,
            |ui| {
                ui.label("会同时删除磁盘上已归档的日志分片，操作不可撤销。");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new(if self.clearing { "清空中…" } else { "清空" })
                                .color(Color32::WHITE),
                        )
                        .fill(pal.danger);
                        if ui.add_enabled(!self.clearing, btn).clicked() {
                            clear_go = true;
                        }
                        if ui.add_enabled(!self.clearing, egui::Button::new("取消")).clicked() {
                            self.clear_confirm_open = false;
                        }
                    });
                });
            },
        );
        if !open_clear {
            self.clear_confirm_open = false;
        }
        if clear_go && !self.clearing {
            self.clearing = true;
            let tx = self.tx.clone();
            spawn(async move {
                clear_logs().await;
                let _ = tx.send(LogsMsg::Cleared);
                repaint();
            });
        }

        // Entry detail modal
        if let Some(entry) = self.selected_entry.clone() {
            let mut open_detail = true;
            modal_window(
                ctx,
                "logs_entry_detail",
                "日志详情",
                640.0,
                &mut open_detail,
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let lvl_color = match entry.level.as_str() {
                            "debug" => pal.text_muted,
                            "info" => pal.info,
                            "warn" => pal.warning,
                            "error" => pal.danger,
                            _ => pal.text_primary,
                        };
                        badge_pill(ui, &entry.level.to_uppercase(), lvl_color);
                        badge_pill(ui, &entry.category, pal.primary);
                        ui.label(
                            RichText::new(format_full_datetime(Some(entry.at)))
                                .monospace()
                                .size(12.0)
                                .color(pal.text_muted),
                        );
                    });
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(pal.bg_code)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("logs_detail_scroll")
                                .max_height(320.0)
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    let mut text_ro = entry.message.as_str();
                                    ui.add(
                                        egui::TextEdit::multiline(&mut text_ro)
                                            .font(egui::TextStyle::Monospace)
                                            .desired_width(f32::INFINITY),
                                    );
                                });
                        });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("复制内容").color(Color32::WHITE),
                                    )
                                    .fill(pal.primary),
                                )
                                .clicked()
                            {
                                match copy_to_clipboard(&entry.message) {
                                    Ok(()) => toast("success", "已复制日志内容"),
                                    Err(e) => toast("error", e),
                                }
                            }
                            if ui.button("关闭").clicked() {
                                self.selected_entry = None;
                            }
                        });
                    });
                },
            );
            if !open_detail {
                self.selected_entry = None;
            }
        }
    }
}
