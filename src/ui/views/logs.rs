// 系统日志视图：单行筛选工具栏、级别统计芯片、等宽日志流、悬浮「回到最新」按钮与详情弹窗
use crate::events::{repaint, toast, AppEvent};
use crate::export::export_to_file;
use crate::i18n::{t, t_fmt, tr};
use crate::logging::{clear_logs, export_logs, get_log_dir, query_logs};
use crate::runtime::spawn;
use crate::types::{LogCounts, LogEntry, LogQuery, LogQueryResult};
use crate::ui::helpers::{copy_to_clipboard, format_full_datetime, format_log_time};
use crate::ui::icons::{paint_icon, Icon};
use crate::ui::theme::{TagColor, ThemePalette};
use crate::ui::transfer::export_stamp;
use crate::ui::views::context::UiShared;
use crate::ui::widgets::{
    ant_button, ant_input_box, ant_select_btn, ant_tag, modal_window, BtnKind, BtnSize,
};
use crate::utils::now_ms;
use egui::{
    pos2, vec2, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Rect, RichText, Sense,
    Shadow, Stroke, Vec2,
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const TIME_RANGES: [(i64, &str); 5] = [
    (0, "logs.rangeAll"),
    (5 * 60_000, "logs.rangeLast5Minutes"),
    (60 * 60_000, "logs.rangeLastHour"),
    (6 * 60 * 60_000, "logs.rangeLast6Hours"),
    (24 * 60 * 60_000, "logs.rangeLast24Hours"),
];

const LIMITS: [usize; 4] = [500, 1000, 5000, 20000];
const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];
const ROW_HEIGHT: f32 = 22.0;
const AWAY_THRESHOLD_PX: f32 = 80.0;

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
    away_from_bottom: bool,
    scroll_to_bottom_once: bool,
    last_max_offset: f32,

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
            away_from_bottom: false,
            scroll_to_bottom_once: false,
            last_max_offset: 0.0,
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
                    toast("success", t("logs.cleared"));
                }
                LogsMsg::Exported(res) => match res {
                    Ok(true) => toast("success", t("logs.exported")),
                    Ok(false) => {}
                    Err(e) => toast("error", format!("{}: {e}", t("logs.exportFailed"))),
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
        if self.pending_refresh && self.last_refresh_at.elapsed() >= Duration::from_millis(700) {
            self.refresh();
        }

        let pal = shared.palette;
        let mut filter_changed = false;

        // 1. 顶部工具栏（直接位于页面底色上，与 LogsView.vue 一致）
        let mut actions_rendered_inline = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 8.0);

            // 搜索框（带搜索图标 + 清除按钮）
            let search_ph = t("logs.searchPlaceholder");
            if ant_input_box(
                ui,
                pal,
                "logs_keyword",
                &mut self.keyword,
                &search_ph,
                180.0,
                Some(Icon::Search),
                true,
            ) {
                filter_changed = true;
            }

            // 时间范围下拉
            let range_key = TIME_RANGES
                .iter()
                .find(|(v, _)| *v == self.range_ms)
                .map(|(_, k)| *k)
                .unwrap_or("logs.rangeAll");
            let range_label = t(range_key);
            let range_resp = ant_select_btn(
                ui,
                pal,
                &range_label,
                Some(96.0),
                BtnSize::Middle,
                None,
                false,
            );
            egui::Popup::menu(&range_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(116.0);
                    for (val, key) in TIME_RANGES {
                        let label = t(key);
                        if ui.selectable_label(self.range_ms == val, label).clicked() {
                            self.range_ms = val;
                            filter_changed = true;
                            ui.close();
                        }
                    }
                });

            // 分类下拉
            let all_cats_lbl = t("logs.allCategories");
            let cat_label = if self.category.is_empty() {
                all_cats_lbl.as_str()
            } else {
                self.category.as_str()
            };
            let cat_resp = ant_select_btn(
                ui,
                pal,
                cat_label,
                Some(96.0),
                BtnSize::Middle,
                None,
                false,
            );
            egui::Popup::menu(&cat_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(114.0);
                    if ui
                        .selectable_label(self.category.is_empty(), &all_cats_lbl)
                        .clicked()
                    {
                        self.category.clear();
                        filter_changed = true;
                        ui.close();
                    }
                    let cats = self.result.categories.clone();
                    for c in cats {
                        if ui.selectable_label(self.category == c, &c).clicked() {
                            self.category = c;
                            filter_changed = true;
                            ui.close();
                        }
                    }
                });

            // 行数上限下拉
            let limit_label = if self.limit >= 1000 {
                t_fmt("logs.limitRowsK", &[("n", &(self.limit / 1000).to_string())])
            } else {
                t_fmt("logs.limitRows", &[("n", &self.limit.to_string())])
            };
            let limit_resp = ant_select_btn(
                ui,
                pal,
                &limit_label,
                Some(78.0),
                BtnSize::Middle,
                None,
                false,
            );
            egui::Popup::menu(&limit_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(92.0);
                    for n in LIMITS {
                        let lbl = if n >= 1000 {
                            t_fmt("logs.limitRowsK", &[("n", &(n / 1000).to_string())])
                        } else {
                            t_fmt("logs.limitRows", &[("n", &n.to_string())])
                        };
                        if ui.selectable_label(self.limit == n, lbl).clicked() {
                            self.limit = n;
                            filter_changed = true;
                            ui.close();
                        }
                    }
                });

            // 级别筛选芯片
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if level_chip(
                    ui,
                    pal,
                    &t_fmt("logs.allLevels", &[("count", &self.result.total.to_string())]),
                    self.levels.is_empty(),
                    pal.primary,
                )
                .clicked()
                {
                    self.levels.clear();
                    filter_changed = true;
                }
                for lvl in LEVELS {
                    let (label, count, color) = match lvl {
                        "debug" => ("DEBUG", self.result.counts.debug, Color32::from_rgb(0x8c, 0x8c, 0x8c)),
                        "info" => ("INFO", self.result.counts.info, Color32::from_rgb(0x16, 0x77, 0xff)),
                        "warn" => ("WARN", self.result.counts.warn, Color32::from_rgb(0xfa, 0xad, 0x14)),
                        _ => ("ERROR", self.result.counts.error, Color32::from_rgb(0xff, 0x4d, 0x4f)),
                    };
                    let selected = self.levels.iter().any(|l| l == lvl);
                    if level_chip(ui, pal, &format!("{label} {count}"), selected, color).clicked() {
                        if selected {
                            self.levels.retain(|l| l != lvl);
                        } else {
                            self.levels.push(lvl.to_string());
                        }
                        filter_changed = true;
                    }
                }
            });

            // 右侧五个操作图标按钮（空间够则同排顶右；不够则换到下一行右对齐）
            let actions_w = 5.0 * 32.0 + 4.0 * 6.0;
            let rem_w = ui.available_rect_before_wrap().width();
            if rem_w >= actions_w {
                actions_rendered_inline = true;
                if rem_w > actions_w {
                    ui.add_space(rem_w - actions_w);
                }
                self.render_toolbar_actions(ui, pal);
            }
        });

        if !actions_rendered_inline {
            let actions_w = 5.0 * 32.0 + 4.0 * 6.0;
            ui.horizontal(|ui| {
                let space = (ui.available_width() - actions_w).max(0.0);
                ui.add_space(space);
                self.render_toolbar_actions(ui, pal);
            });
        }

        if filter_changed {
            self.refresh();
        }

        ui.add_space(10.0);

        // 2. 命中统计元信息
        let meta = t_fmt(
            "logs.meta",
            &[
                ("matched", &self.result.matched.to_string()),
                ("shown", &self.result.entries.len().to_string()),
            ],
        );
        let extra = if self.result.matched > self.result.entries.len() {
            t("logs.metaLimitHint")
        } else {
            String::new()
        };
        ui.label(
            RichText::new(format!("{meta}{extra}"))
                .size(12.0)
                .color(pal.text_muted),
        );

        ui.add_space(10.0);

        // 3. 日志主区域（--kal-code-bg 底色，10px 圆角，无多余头部）
        let avail_h = (ui.available_height() - 4.0).max(340.0);
        let body_frame = Frame::new()
            .fill(pal.bg_code)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(10))
            .shadow(Shadow::NONE)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height((avail_h - 18.0).max(320.0));

                if self.result.entries.is_empty() {
                    self.away_from_bottom = false;
                    ui.centered_and_justified(|ui| {
                        let empty_msg = if self.result.total > 0 {
                            t("logs.noMatch")
                        } else {
                            t("logs.empty")
                        };
                        ui.label(RichText::new(empty_msg).size(13.0).color(pal.text_muted));
                    });
                } else {
                    let entries = &self.result.entries;
                    let total_rows = entries.len();
                    let mut clicked_entry: Option<LogEntry> = None;

                    let stick = self.auto_follow || self.scroll_to_bottom_once;
                    let mut sa = egui::ScrollArea::vertical()
                        .id_salt("logs_scroll_area")
                        .max_height((avail_h - 18.0).max(320.0))
                        .auto_shrink([false, false])
                        .stick_to_bottom(stick);
                    if self.scroll_to_bottom_once {
                        sa = sa.vertical_scroll_offset(self.last_max_offset);
                        self.scroll_to_bottom_once = false;
                    }
                    let scroll_out = sa.show_rows(ui, ROW_HEIGHT, total_rows, |ui, row_range| {
                            for idx in row_range {
                                let entry = &entries[idx];
                                let lvl_color = match entry.level.as_str() {
                                    "debug" => Color32::from_rgb(0x8c, 0x8c, 0x8c),
                                    "info" => Color32::from_rgb(0x16, 0x77, 0xff),
                                    "warn" => Color32::from_rgb(0xfa, 0xad, 0x14),
                                    "error" => Color32::from_rgb(0xff, 0x4d, 0x4f),
                                    _ => pal.text_primary,
                                };
                                let row_rect = Rect::from_min_size(
                                    ui.cursor().min,
                                    vec2(ui.available_width(), ROW_HEIGHT),
                                );
                                if ui.rect_contains_pointer(row_rect) {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        CornerRadius::same(4),
                                        pal.fill_hover,
                                    );
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                let resp = ui
                                    .horizontal(|ui| {
                                        ui.set_height(ROW_HEIGHT);
                                        ui.spacing_mut().item_spacing.x = 0.0;

                                        // 6px 圆点
                                        let (dot_r, _) =
                                            ui.allocate_exact_size(vec2(22.0, ROW_HEIGHT), Sense::hover());
                                        if ui.is_rect_visible(dot_r) {
                                            ui.painter().circle_filled(
                                                dot_r.center(),
                                                3.0,
                                                lvl_color,
                                            );
                                        }

                                        // 150px 时间戳
                                        ui.add_sized(
                                            [148.0, ROW_HEIGHT],
                                            egui::Label::new(
                                                RichText::new(format_log_time(entry.at))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(pal.text_muted),
                                            ),
                                        );

                                        // 110px 分类
                                        ui.add_sized(
                                            [110.0, ROW_HEIGHT],
                                            egui::Label::new(
                                                RichText::new(&entry.category)
                                                    .size(11.5)
                                                    .color(pal.text_muted),
                                            )
                                            .truncate(),
                                        );

                                        // 消息正文
                                        let single_line = entry.message.replace('\n', " ↵ ");
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(single_line)
                                                    .monospace()
                                                    .size(12.0)
                                                    .color(lvl_color),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        )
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

                    let max_offset =
                        (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                    self.last_max_offset = max_offset;
                    let dist = (max_offset - scroll_out.state.clamped_offset().y).max(0.0);
                    self.away_from_bottom = dist > AWAY_THRESHOLD_PX;

                    if let Some(entry) = clicked_entry {
                        self.selected_entry = Some(entry);
                    }
                }
            });

        // 向上翻看时右下角悬浮「回到最新」按钮
        if self.away_from_bottom && !self.result.entries.is_empty() {
            let body_rect = body_frame.response.rect;
            let btn_pos = pos2(body_rect.max.x - 88.0, body_rect.max.y - 62.0);
            egui::Area::new(egui::Id::NULL.with("logs_back_to_bottom"))
                .order(egui::Order::Foreground)
                .fixed_pos(btn_pos)
                .show(ui.ctx(), |ui| {
                    let (rect, resp) = ui.allocate_exact_size(vec2(58.0, 46.0), Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let fill = if resp.hovered() {
                        pal.primary_hover
                    } else {
                        pal.primary
                    };
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(12), fill);
                    let icon_rect = Rect::from_center_size(
                        pos2(rect.center().x, rect.min.y + 15.0),
                        Vec2::splat(14.0),
                    );
                    paint_vertical_align_bottom(p, icon_rect, Color32::WHITE);
                    let galley = p.layout_no_wrap(
                        t("logs.backToLatest"),
                        FontId::proportional(11.0),
                        Color32::WHITE,
                    );
                    p.galley(
                        pos2(
                            rect.center().x - galley.size().x * 0.5,
                            rect.max.y - 17.0,
                        ),
                        galley,
                        Color32::WHITE,
                    );
                    if resp.clicked() {
                        self.scroll_to_bottom_once = true;
                    }
                });
        }

        self.show_modals(ui.ctx(), shared);
    }

    fn render_toolbar_actions(&mut self, ui: &mut egui::Ui, pal: &ThemePalette) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            // 1) 自动跟随开关（VerticalAlignBottom 图标）
            let follow_tip = if !self.auto_follow {
                t("logs.followOff")
            } else if self.away_from_bottom {
                t("logs.followPaused")
            } else {
                t("logs.followOn")
            };
            if follow_icon_button(ui, pal, self.auto_follow)
                .on_hover_text(follow_tip)
                .clicked()
            {
                self.auto_follow = !self.auto_follow;
                if self.auto_follow {
                    self.scroll_to_bottom_once = true;
                }
            }

            // 2) 刷新
            if ant_button(
                ui,
                pal,
                "",
                BtnKind::Default,
                BtnSize::Middle,
                Some(Icon::Refresh),
            )
            .on_hover_text(t("common.refresh"))
            .clicked()
            {
                self.refresh();
            }

            // 3) 导出日志
            if ant_button(
                ui,
                pal,
                "",
                BtnKind::Default,
                BtnSize::Middle,
                Some(Icon::Download),
            )
            .on_hover_text(t("logs.downloadFiltered"))
            .clicked()
            {
                let content = export_logs(Some(self.build_query(Some(20_000))));
                if content.is_empty() {
                    toast("info", t("logs.exportEmpty"));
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

            // 4) 打开日志目录
            if ant_button(
                ui,
                pal,
                "",
                BtnKind::Default,
                BtnSize::Middle,
                Some(Icon::Folder),
            )
            .on_hover_text(t("logs.openLogDir"))
            .clicked()
            {
                let dir = get_log_dir();
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = open::that_detached(&dir) {
                    toast("error", format!("{}: {e}", t("tools.openDirFailed")));
                }
            }

            // 5) 清空日志
            if ant_button(
                ui,
                pal,
                "",
                BtnKind::Danger,
                BtnSize::Middle,
                Some(Icon::Trash),
            )
            .on_hover_text(t("logs.clearLogs"))
            .clicked()
            {
                self.clear_confirm_open = true;
            }
        });
    }

    fn show_modals(&mut self, ctx: &egui::Context, shared: &mut UiShared<'_>) {
        let pal = shared.palette;

        // 清空确认弹窗
        let mut open_clear = self.clear_confirm_open;
        let mut clear_go = false;
        modal_window(
            ctx,
            "logs_clear_confirm",
            &t("logs.clearTitle"),
            420.0,
            &mut open_clear,
            |ui| {
                ui.label(
                    RichText::new(t("logs.clearContent"))
                        .size(14.0)
                        .color(pal.text_primary),
                );
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let lbl = if self.clearing {
                            tr("logs.clearing", "清空中…")
                        } else {
                            t("common.clear")
                        };
                        let btn_resp =
                            ant_button(ui, pal, &lbl, BtnKind::Danger, BtnSize::Middle, None);
                        if !self.clearing && btn_resp.clicked() {
                            clear_go = true;
                        }
                        let cancel_resp = ant_button(
                            ui,
                            pal,
                            &t("common.cancel"),
                            BtnKind::Default,
                            BtnSize::Middle,
                            None,
                        );
                        if !self.clearing && cancel_resp.clicked() {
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

        // 日志详情弹窗
        if let Some(entry) = self.selected_entry.clone() {
            let mut open_detail = true;
            modal_window(
                ctx,
                "logs_entry_detail",
                &t("common.details"),
                640.0,
                &mut open_detail,
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let lvl_tag = match entry.level.as_str() {
                            "info" => TagColor::Processing,
                            "warn" => TagColor::Warning,
                            "error" => TagColor::Error,
                            _ => TagColor::Default,
                        };
                        let _ = ant_tag(ui, pal, &entry.level.to_uppercase(), lvl_tag);
                        let _ = ant_tag(ui, pal, &entry.category, TagColor::Purple);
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
                                            .frame(Frame::NONE)
                                            .desired_width(f32::INFINITY),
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
                                &t("common.copy"),
                                BtnKind::Primary,
                                BtnSize::Middle,
                                Some(Icon::Copy),
                            )
                            .clicked()
                            {
                                match copy_to_clipboard(&entry.message) {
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

fn level_chip(
    ui: &mut egui::Ui,
    pal: &ThemePalette,
    label: &str,
    selected: bool,
    active_color: Color32,
) -> egui::Response {
    let font = FontId::proportional(12.5);
    let fg = if selected {
        active_color
    } else {
        pal.text_primary
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let w = (galley.size().x + 12.0).max(34.0);
    let h = 32.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let (fill, border) = if selected {
            (
                Color32::from_rgba_unmultiplied(
                    active_color.r(),
                    active_color.g(),
                    active_color.b(),
                    26,
                ),
                active_color,
            )
        } else if resp.hovered() {
            (pal.bg_card, pal.primary)
        } else {
            (pal.bg_card, pal.border_control)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(16),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(
            pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }
    resp
}

fn follow_icon_button(ui: &mut egui::Ui, pal: &ThemePalette, active: bool) -> egui::Response {
    let size = 32.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let (fill, border, fg) = if active {
            let c = if hovered {
                pal.primary_hover
            } else {
                pal.primary
            };
            (c, c, Color32::WHITE)
        } else {
            (
                pal.bg_card,
                if hovered {
                    pal.primary_hover
                } else {
                    pal.border_control
                },
                if hovered {
                    pal.primary_hover
                } else {
                    pal.text_primary
                },
            )
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(8),
            fill,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let ir = Rect::from_center_size(rect.center(), Vec2::splat(14.0));
        paint_vertical_align_bottom(ui.painter(), ir, fg);
    }
    resp
}

fn paint_vertical_align_bottom(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let pt = |nx: f32, ny: f32| pos2(c.x + (nx - 0.5) * s, c.y + (ny - 0.5) * s);
    let sw = (s / 14.0 * 1.25).clamp(1.0, 1.8);
    let stroke = Stroke::new(sw, color);
    // 顶部横线 + 向下箭头 + 底部横线（VerticalAlignBottomOutlined）
    painter.line_segment([pt(0.50, 0.18), pt(0.50, 0.66)], stroke);
    painter.add(egui::Shape::line(
        vec![pt(0.28, 0.44), pt(0.50, 0.66), pt(0.72, 0.44)],
        stroke,
    ));
    painter.line_segment([pt(0.20, 0.82), pt(0.80, 0.82)], stroke);
}

#[allow(dead_code)]
fn _use_paint_icon(_p: &egui::Painter, _r: Rect, _ic: Icon, _c: Color32) {
    paint_icon(_p, _r, _ic, _c);
}
