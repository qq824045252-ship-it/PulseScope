use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::model::{DecodedFrame, EventKind, LogFilter, PoppetPolarity};
use crate::poller::RAW_SCAN_START;
use crate::ui::wizard::format_live_probe;
use crate::ui::{
    BtnStyle, EditField, ICON_COLLAPSE_DRAWER_SVG, ICON_EXPORT_SVG, ICON_IMPORT_SVG,
    PulseScopeApp, RightTab, dark_btn, icon_btn,
};
use crate::wizard::{
    ChamberSignalKind, CleaningMode, PointSlotKind, PoppetActionKind, PoppetStatusKind,
    PulseSignalKind, WizardAnalogItem, WizardLaneConfig,
};

/// 右侧浮动诊断抽屉：原始寄存器 | 变化流水（正序自动滚底） | 点表（当前配置 / 点位明细）
pub fn render_right_drawer(
    app: &PulseScopeApp,
    frame: Option<&DecodedFrame>,
    probe_frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let table = &app.table;
    let history = &app.history;
    let active_tab = app.right_tab;
    let allow_live_write = app.allow_live_write;
    let log_filter = app.log_filter;
    let log_scroll_handle = &app.log_scroll_handle;
    let tab_header = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_1p5()
        .pb_2()
        .border_b_1()
        .border_color(rgb(0x22252b))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    dark_btn(
                        "rtab-reg",
                        "原始寄存器",
                        if active_tab == RightTab::Registers {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_tab = RightTab::Registers;
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                )
                .child(
                    dark_btn(
                        "rtab-log",
                        format!("变化流水 {}", history.logs.len()),
                        if active_tab == RightTab::Logs {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_tab = RightTab::Logs;
                        this.log_scroll_handle.scroll_to_bottom();
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                )
                .child(
                    dark_btn(
                        "rtab-pt",
                        format!("点表 {}", table.effective_rows.len()),
                        if active_tab == RightTab::PointTable {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right_tab = RightTab::PointTable;
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(match active_tab {
                    RightTab::Registers => if app.is_playback() {
                        div()
                            .id("toggle-live-write")
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .text_xs()
                            .bg(rgb(0x262118))
                            .border_1()
                            .border_color(rgb(0xd99b38))
                            .text_color(rgb(0xf5d08a))
                            .child("回放只读")
                            .into_any_element()
                    } else {
                        div()
                            .id("toggle-live-write")
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_xs()
                            .bg(if allow_live_write { rgb(0x881337) } else { rgb(0x22252b) })
                            .border_1()
                            .border_color(if allow_live_write { rgb(0xf43f5e) } else { rgb(0x333740) })
                            .text_color(if allow_live_write { rgb(0xfecdd3) } else { rgb(0xfbbf24) })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_live_write(cx)))
                            .child(if allow_live_write { "FC06已解锁" } else { "只读" })
                            .into_any_element()
                    },
                    RightTab::Logs => div()
                        .id("log-tools-wrap")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn(
                                "log-filter",
                                log_filter.label(),
                                if log_filter == LogFilter::All {
                                    BtnStyle::Ghost
                                } else {
                                    BtnStyle::Primary
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_log_filter(cx))),
                        )
                        .child(
                            dark_btn("log-clear", "清空", BtnStyle::Ghost).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.history.clear_logs();
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element(),
                    RightTab::PointTable => div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn("pt-edit-struct", "引导", BtnStyle::Ghost).on_click(
                                cx.listener(|this, _, _, cx| this.open_wizard(cx)),
                            ),
                        )
                        .child(
                            icon_btn(
                                "pt-exp-top",
                                ICON_EXPORT_SVG,
                                "另存为点表 (.xlsx)",
                                BtnStyle::Normal,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.save_wizard_xlsx(cx))),
                        )
                        .child(
                            icon_btn(
                                "pt-imp-top",
                                ICON_IMPORT_SVG,
                                "导入通用点表 (.xlsx)",
                                BtnStyle::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.import_excel(cx))),
                        )
                        .into_any_element(),
                })
                .child(
                    icon_btn(
                        "drawer-collapse-btn",
                        ICON_COLLAPSE_DRAWER_SVG,
                        "收起寄存器·流水抽屉 (Esc)",
                        BtnStyle::Ghost,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_drawer = false;
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                ),
        );

    let body = match active_tab {
        RightTab::Registers => render_raw_registers_tab(app, frame, probe_frame, cx).into_any_element(),
        RightTab::Logs => {
            let mut log_list = div()
                .id("log-list-scroll")
                .track_scroll(log_scroll_handle)
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .gap_1()
                .pt_2()
                .overflow_y_scroll();

            let mut count = 0usize;
            for ev in history.logs.iter().filter(|ev| match log_filter {
                LogFilter::All => true,
                LogFilter::Poppet => ev.kind == EventKind::Poppet,
                LogFilter::Anomaly => ev.kind == EventKind::Anomaly,
            }) {
                count += 1;
                let color = match ev.kind {
                    EventKind::Anomaly => rgb(0xfda4af),
                    EventKind::Poppet => rgb(0xfde68a),
                    EventKind::Pulse => rgb(0x9ad4ce),
                    EventKind::Info => rgb(0x9ea4b0),
                };
                log_list = log_list.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x111214))
                        .text_xs()
                        .text_color(color)
                        .child(format!("{}  [{}]  {}", ev.timestamp, ev.addr, ev.message)),
                );
            }
            if count == 0 {
                log_list = log_list.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(0x111214))
                        .text_xs()
                        .text_color(rgb(0x6e7582))
                        .child("暂无过程变化记录。联机后，每次箱体/阀门状态切换、脉冲阀喷吹及异常将从上往下自动追加。"),
                );
            }
            log_list.into_any_element()
        }
        RightTab::PointTable => render_unified_point_table(app, probe_frame, cx).into_any_element(),
    };

    div()
        .id("diag-drawer-panel")
        .flex()
        .flex_col()
        .w(px(410.0))
        .h_full()
        .min_h(px(0.0))
        .p_3()
        .bg(rgb(0x181a1e))
        .border_l_1()
        .border_color(rgb(0x333740))
        .overflow_hidden()
        .child(tab_header)
        .child(body)
}


/// 统一可编辑「点表」面板（唯一寄存器号真相源）：
/// 引导定型后信号类型已固定，此处只展示当前架构实际用到的信号分组，
/// 支持起址顺排、展开逐点手写非连续寄存器号、实时读数核对、应用生效与另存为标准配置。
fn render_unified_point_table(
    app: &PulseScopeApp,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let table = &app.table;
    let profile = &app.wizard_profile;
    let lane_count = profile.lanes.len();
    let lane_idx = app.wizard_lane_idx.min(lane_count.saturating_sub(1));

    let mut scroll = div()
        .id("pt-unified-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap_2()
        .pt_2()
        .overflow_y_scroll();

    if let Some(lane) = profile.lanes.get(lane_idx) {
        let mode_str = match lane.mode {
            CleaningMode::Offline => "离线",
            CleaningMode::Online => "在线",
        };
        let signal_summary = match lane.mode {
            CleaningMode::Offline => {
                let act = match lane.poppet_action_kind {
                    PoppetActionKind::SingleBit => "单线圈",
                    PoppetActionKind::DualBit => "双线圈",
                };
                let st = match lane.poppet_status_kind {
                    PoppetStatusKind::None => "无限位",
                    PoppetStatusKind::SingleCloseLimit => "单关限位",
                    PoppetStatusKind::DualLimit => "双限位",
                };
                let pl = match lane.pulse_kind {
                    PulseSignalKind::IntIndex => "脉冲Int",
                    PulseSignalKind::SharedBitmap => "脉冲共用Bool",
                    PulseSignalKind::MatrixBitmap => "脉冲独立Bool",
                };
                format!("{} · {} · {} · {}", mode_str, act, st, pl)
            }
            CleaningMode::Online => {
                let ch = match lane.chamber_kind {
                    ChamberSignalKind::IntIndex => "箱体Int",
                    ChamberSignalKind::Bitmap => "箱体Bool",
                    ChamberSignalKind::None => "无箱体号",
                };
                let pl = match lane.pulse_kind {
                    PulseSignalKind::IntIndex => "脉冲Int",
                    PulseSignalKind::SharedBitmap => "脉冲共用Bool",
                    PulseSignalKind::MatrixBitmap => "脉冲独立Bool",
                };
                format!("{} · {} · {}", mode_str, ch, pl)
            }
        };

        // 1. 已定型架构摘要 + 改结构 / 载入标准配置
        let mut header_card = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p_2()
            .rounded_md()
            .bg(rgb(0x131519))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0x9ad4ce))
                            .child(format!("已定型点表（共 {} 路）", lane_count)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                dark_btn("pt-load-std", "载入标准配置", BtnStyle::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_wizard_json(cx);
                                    })),
                            )
                            .child(
                                dark_btn("pt-change-struct", "修改结构", BtnStyle::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| this.open_wizard(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x9ea4b0))
                    .child(format!("{}：{}", lane.name, signal_summary)),
            );

        if lane_count > 1 {
            let mut lane_tabs = div().flex().flex_row().flex_wrap().gap_1().pt_0p5();
            for (idx, l) in profile.lanes.iter().enumerate() {
                lane_tabs = lane_tabs.child(
                    dark_btn(
                        ("pt-lane-tab", idx),
                        l.name.clone(),
                        if idx == lane_idx {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wizard_lane_idx = idx;
                        this.editing_field = None;
                        cx.notify();
                    })),
                );
            }
            header_card = header_card.child(lane_tabs);
        }
        scroll = scroll.child(header_card);

        // 2. 规模 / 极性 + 各定型信号寄存器号（起址顺排 + 展开逐点可改）
        let n_ch = lane
            .chamber_count
            .trim()
            .parse::<u16>()
            .unwrap_or(12)
            .clamp(1, 64);
        let n_vl = lane
            .valve_count
            .trim()
            .parse::<u16>()
            .unwrap_or(13)
            .clamp(1, 64);

        let mut lane_card = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p_2()
            .rounded_md()
            .bg(rgb(0x111214))
            .border_1()
            .border_color(rgb(0x22252b))
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(0x9ea4b0)).child("箱数"))
                            .child(drawer_input(
                                app,
                                ("pt-ch-cnt", lane_idx),
                                "12",
                                EditField::WizChamberCount(lane_idx),
                                44.0,
                                cx,
                            ))
                            .child(div().text_xs().text_color(rgb(0x9ea4b0)).child("阀数"))
                            .child(drawer_input(
                                app,
                                ("pt-vl-cnt", lane_idx),
                                "13",
                                EditField::WizValveCount(lane_idx),
                                44.0,
                                cx,
                            )),
                    )
                    .child(if lane.mode == CleaningMode::Offline {
                        let is_rev = lane.poppet_polarity == PoppetPolarity::EnergizeToOpen;
                        dark_btn(
                            ("pt-pol-toggle", lane_idx),
                            if is_rev { "极性: 得电=开" } else { "极性: 得电=关" },
                            if is_rev { BtnStyle::Primary } else { BtnStyle::Ghost },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                l.poppet_polarity = match l.poppet_polarity {
                                    PoppetPolarity::EnergizeToClose => {
                                        PoppetPolarity::EnergizeToOpen
                                    }
                                    PoppetPolarity::EnergizeToOpen => {
                                        PoppetPolarity::EnergizeToClose
                                    }
                                };
                            }
                            cx.notify();
                        }))
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            )
            .child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(0x131519))
                    .border_1()
                    .border_color(rgb(0x22252b))
                    .text_xs()
                    .text_color(rgb(0x7c8390))
                    .child("支持字址(40020)或位址(40020:0) · ↑↓/±微调 · Enter下一项 · Del清空 · Ctrl+V粘贴"),
            );

        match lane.mode {
            CleaningMode::Offline => {
                lane_card = lane_card.child(render_bitmap_slot_group(
                    app,
                    lane,
                    lane_idx,
                    PointSlotKind::PoppetOn,
                    "提升阀得电",
                    "箱",
                    n_ch,
                    "如 40020",
                    EditField::WizPoppetOnAddr(lane_idx),
                    frame,
                    cx,
                ));
                if lane.poppet_action_kind == PoppetActionKind::DualBit {
                    lane_card = lane_card.child(render_bitmap_slot_group(
                        app,
                        lane,
                        lane_idx,
                        PointSlotKind::PoppetOff,
                        "提升阀失电",
                        "箱",
                        n_ch,
                        "如 40021",
                        EditField::WizPoppetOffAddr(lane_idx),
                        frame,
                        cx,
                    ));
                }
                if lane.poppet_status_kind == PoppetStatusKind::DualLimit {
                    lane_card = lane_card.child(render_bitmap_slot_group(
                        app,
                        lane,
                        lane_idx,
                        PointSlotKind::PoppetOpen,
                        "开到位限位",
                        "箱",
                        n_ch,
                        "如 40023",
                        EditField::WizPoppetOpenAddr(lane_idx),
                        frame,
                        cx,
                    ));
                }
                if lane.poppet_status_kind != PoppetStatusKind::None {
                    lane_card = lane_card.child(render_bitmap_slot_group(
                        app,
                        lane,
                        lane_idx,
                        PointSlotKind::PoppetClose,
                        "关到位限位",
                        "箱",
                        n_ch,
                        "如 40024",
                        EditField::WizPoppetCloseAddr(lane_idx),
                        frame,
                        cx,
                    ));
                    lane_card = lane_card.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .w(px(76.0))
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(rgb(0x9ea4b0))
                                    .child("告警宽限"),
                            )
                            .child(drawer_input(
                                app,
                                ("pt-mismatch-ms", lane_idx),
                                "3000",
                                EditField::WizMismatchMs(lane_idx),
                                74.0,
                                cx,
                            ))
                            .child(div().text_xs().text_color(rgb(0x6e7582)).child("ms")),
                    );
                }
            }
            CleaningMode::Online => match lane.chamber_kind {
                ChamberSignalKind::IntIndex => {
                    lane_card = lane_card.child(drawer_int_addr_row(
                        app,
                        "箱体号 Int",
                        ("pt-ch-addr", lane_idx),
                        "如 40020",
                        EditField::WizChamberAddr(lane_idx),
                        &lane.chamber_addr,
                        frame,
                        cx,
                    ));
                }
                ChamberSignalKind::Bitmap => {
                    lane_card = lane_card.child(render_bitmap_slot_group(
                        app,
                        lane,
                        lane_idx,
                        PointSlotKind::Chamber,
                        "箱体号 Bool",
                        "箱",
                        n_ch,
                        "如 40020",
                        EditField::WizChamberAddr(lane_idx),
                        frame,
                        cx,
                    ));
                }
                ChamberSignalKind::None => {}
            },
        }

        match lane.pulse_kind {
            PulseSignalKind::IntIndex => {
                lane_card = lane_card.child(drawer_int_addr_row(
                    app,
                    "脉冲阀 Int",
                    ("pt-pulse-addr", lane_idx),
                    "如 40028",
                    EditField::WizPulseAddr(lane_idx),
                    &lane.pulse_addr,
                    frame,
                    cx,
                ));
            }
            PulseSignalKind::SharedBitmap => {
                lane_card = lane_card.child(render_bitmap_slot_group(
                    app,
                    lane,
                    lane_idx,
                    PointSlotKind::Pulse,
                    "脉冲阀 Bool",
                    "阀",
                    n_vl,
                    "如 40028",
                    EditField::WizPulseAddr(lane_idx),
                    frame,
                    cx,
                ));
            }
            PulseSignalKind::MatrixBitmap => {
                lane_card = lane_card.child(drawer_int_addr_row(
                    app,
                    "脉冲矩阵起址",
                    ("pt-pulse-addr", lane_idx),
                    "如 40028",
                    EditField::WizPulseAddr(lane_idx),
                    &lane.pulse_addr,
                    frame,
                    cx,
                ));
            }
        }

        scroll = scroll.child(lane_card);
    }

    // 3. 模拟量（支持一键顺排填址、全选/清空、逐行 ± 微调与实时读数）
    let all_analogs_enabled =
        !profile.analogs.is_empty() && profile.analogs.iter().all(|a| a.enabled);
    let mut analog_card = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .p_2()
        .rounded_md()
        .bg(rgb(0x111214))
        .border_1()
        .border_color(rgb(0x22252b))
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0xd0d4dc))
                        .child("模拟量（留空忽略）"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn("pt-ana-autofill", "顺排填址", BtnStyle::Primary).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.autofill_analog_addrs(cx);
                                }),
                            ),
                        )
                        .child(
                            dark_btn(
                                "pt-ana-toggle-all",
                                if all_analogs_enabled { "全关" } else { "全开" },
                                BtnStyle::Ghost,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let target = !all_analogs_enabled;
                                for a in &mut this.wizard_profile.analogs {
                                    a.enabled = target;
                                }
                                this.sync_wizard_probe(cx);
                                cx.notify();
                            })),
                        )
                        .child(
                            dark_btn("pt-ana-clear", "清空", BtnStyle::Ghost).on_click(
                                cx.listener(|this, _, _, cx| {
                                    for a in &mut this.wizard_profile.analogs {
                                        a.addr.clear();
                                    }
                                    this.ime_marked_range = None;
                                    this.wizard_error = None;
                                    this.sync_wizard_probe(cx);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            dark_btn("pt-ana-add", "+ 新增", BtnStyle::Ghost).on_click(
                                cx.listener(|this, _, _, cx| {
                                    let next_no = this.wizard_profile.analogs.len() + 1;
                                    this.wizard_profile.analogs.push(WizardAnalogItem {
                                        name: format!("模拟量 {}", next_no),
                                        addr: String::new(),
                                        enabled: true,
                                    });
                                    this.wizard_error = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        );

    for (idx, item) in profile.analogs.iter().enumerate() {
        let (probe_text, probe_color) = format_live_probe(&item.addr, false, frame);
        let addr_field = EditField::WizAnalogAddr(idx);
        analog_card = analog_card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    dark_btn(
                        ("pt-ana-en", idx),
                        if item.enabled { "✓" } else { "○" },
                        if item.enabled {
                            BtnStyle::Success
                        } else {
                            BtnStyle::Ghost
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(a) = this.wizard_profile.analogs.get_mut(idx) {
                            a.enabled = !a.enabled;
                        }
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                )
                .child(drawer_input(
                    app,
                    ("pt-ana-name", idx),
                    "名称",
                    EditField::WizAnalogName(idx),
                    72.0,
                    cx,
                ))
                .child(drawer_input(
                    app,
                    ("pt-ana-addr", idx),
                    "如 40010",
                    addr_field,
                    74.0,
                    cx,
                ))
                .child(
                    div()
                        .id(("pt-ana-dec", idx))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x181a1e))
                        .border_1()
                        .border_color(rgb(0x2b2f38))
                        .hover(|s| s.bg(rgb(0x22252b)))
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.step_register_field(addr_field, -1, cx);
                            window.focus(&this.focus_handle, cx);
                        }))
                        .child("−"),
                )
                .child(
                    div()
                        .id(("pt-ana-inc", idx))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x181a1e))
                        .border_1()
                        .border_color(rgb(0x2b2f38))
                        .hover(|s| s.bg(rgb(0x22252b)))
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.step_register_field(addr_field, 1, cx);
                            window.focus(&this.focus_handle, cx);
                        }))
                        .child("+"),
                )
                .child(
                    div()
                        .flex_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x131519))
                        .border_1()
                        .border_color(rgb(0x22252b))
                        .text_xs()
                        .text_color(probe_color)
                        .overflow_hidden()
                        .child(probe_text),
                )
                .child(
                    dark_btn(("pt-ana-del", idx), "×", BtnStyle::Ghost).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if idx < this.wizard_profile.analogs.len() {
                                this.wizard_profile.analogs.remove(idx);
                                this.editing_field = None;
                                this.ime_marked_range = None;
                                this.wizard_error = None;
                                this.sync_wizard_probe(cx);
                                cx.notify();
                            }
                        },
                    )),
                ),
        );
    }
    scroll = scroll.child(analog_card);

    // 4. 当前已生效点表的运行态摘要与分组勾选（有生效点表时展示）
    if !table.is_empty() {
        let draft_all_online = !profile.lanes.is_empty()
            && profile.lanes.iter().all(|l| l.mode == CleaningMode::Online);
        let table_has_poppet = table.group_options.iter().any(|o| {
            matches!(
                o.group.chamber_source,
                crate::model::ChamberSource::PoppetBitmap { .. }
            )
        });
        if draft_all_online && table_has_poppet {
            scroll = scroll.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x111214))
                    .border_1()
                    .border_color(rgb(0x22252b))
                    .gap_1()
                    .text_xs()
                    .child(
                        div()
                            .text_color(rgb(0x9ea4b0))
                            .child(format!(
                                "当前运行旧点表: {} ({} 点)",
                                table.source_name,
                                table.effective_rows.len()
                            )),
                    )
                    .child(
                        div()
                            .text_color(rgb(0x79c0b8))
                            .child("填好上方在线寄存器号后点击底部「应用生效」即可切换"),
                    ),
            );
        } else {
        let ranges = table.coalesce_read_ranges(8, 120);
        let range_text = if ranges.is_empty() {
            "无".to_string()
        } else {
            ranges
                .iter()
                .map(|r| format!("{}..={} ({}词)", r.start_addr, r.end_addr(), r.count))
                .collect::<Vec<_>>()
                .join(" , ")
        };

        let mut runtime_card = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .p_2()
            .rounded_md()
            .bg(rgb(0x111214))
            .border_1()
            .border_color(rgb(0x22252b))
            .gap_1p5()
            .text_xs()
            .child(
                div()
                    .text_color(rgb(0x9ea4b0))
                    .child(format!(
                        "已生效: {} ({} 点)",
                        table.source_name,
                        table.effective_rows.len()
                    )),
            )
            .child(
                div()
                    .text_color(rgb(0x79c0b8))
                    .child(format!("FC03 合并读段: {}", range_text)),
            );

        if !table.group_options.is_empty() {
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (gi, opt) in table.group_options.iter().enumerate() {
                let enabled = table.enabled_groups.contains(&opt.key);
                let key = opt.key.clone();
                chips = chips.child(
                    dark_btn(
                        ("grp-use", gi),
                        format!("{} {}", if enabled { "✓" } else { "○" }, opt.group.name),
                        if enabled {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_group(&key, cx);
                    })),
                );
            }
            runtime_card = runtime_card.child(chips);

            for (gi, opt) in table.group_options.iter().enumerate() {
                let (on_key, off_key) = crate::model::poppet_signal_keys(&opt.key);
                let is_poppet = matches!(
                    opt.group.chamber_source,
                    crate::model::ChamberSource::PoppetBitmap { .. }
                );
                if !is_poppet {
                    continue;
                }
                let mut sig_row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(div().text_color(rgb(0x9ea4b0)).child("线圈:"));
                for (si, (sig_key, sig_label)) in
                    [(on_key, "得电"), (off_key, "失电")].into_iter().enumerate()
                {
                    let enabled = table.enabled_signals.contains(&sig_key);
                    let key = sig_key.clone();
                    sig_row = sig_row.child(
                        dark_btn(
                            ("poppet-sig", gi * 10 + si),
                            format!("{} {}", if enabled { "✓" } else { "○" }, sig_label),
                            if enabled {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_signal(&key, cx);
                        })),
                    );
                }
                runtime_card = runtime_card.child(sig_row);
            }
        }
        scroll = scroll.child(runtime_card);
        }
    }

    let mut wrapper = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap_2()
        .child(scroll);

    if let Some(err) = app.wizard_error.as_deref() {
        wrapper = wrapper.child(
            div()
                .flex_shrink_0()
                .px_2()
                .py_1p5()
                .rounded_md()
                .bg(rgb(0x4c0519))
                .border_1()
                .border_color(rgb(0xf43f5e))
                .text_xs()
                .text_color(rgb(0xfecdd3))
                .child(err.to_string()),
        );
    }

    wrapper.child(
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1p5()
            .pt_1()
            .border_t_1()
            .border_color(rgb(0x22252b))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        dark_btn("pt-cfg-apply", "应用生效", BtnStyle::Success)
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_wizard_profile(cx);
                            })),
                    )
                    .child(
                        dark_btn("pt-cfg-reload", "重置", BtnStyle::Ghost).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.reload_wizard_profile_from_table(cx);
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        dark_btn("pt-save-std", "另存为标准配置 (.json)", BtnStyle::Primary)
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_wizard_json(cx);
                            })),
                    )
                    .child(
                        dark_btn("pt-save-xlsx", "另存为 .xlsx", BtnStyle::Normal).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.save_wizard_xlsx(cx);
                            }),
                        ),
                    ),
            ),
    )
}

/// 位图信号分组行：顶部起址顺排输入框 + 实时读数 + 展开逐点手写任意非连续寄存器号。
#[allow(clippy::too_many_arguments)]
fn render_bitmap_slot_group(
    app: &PulseScopeApp,
    lane: &WizardLaneConfig,
    lane_idx: usize,
    slot_kind: PointSlotKind,
    label: &'static str,
    unit: &'static str,
    count: u16,
    placeholder: &'static str,
    start_field: EditField,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let slot_code = match slot_kind {
        PointSlotKind::PoppetOn => 1usize,
        PointSlotKind::PoppetOff => 2,
        PointSlotKind::PoppetOpen => 3,
        PointSlotKind::PoppetClose => 4,
        PointSlotKind::Chamber => 5,
        PointSlotKind::Pulse => 6,
    };
    let start_str = lane.start_addr_for(slot_kind);
    let overrides = lane.overrides_for(slot_kind);
    let override_cnt = overrides.values().filter(|v| !v.trim().is_empty()).count();
    let expanded = app.expanded_slots.contains(&(lane_idx, slot_kind));
    let (probe_text, probe_color) = format_live_probe(start_str, true, frame);

    let mut group = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .w(px(72.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .child(label),
                )
                .child(drawer_input(
                    app,
                    ("pt-slot-start", lane_idx * 10 + slot_code),
                    placeholder,
                    start_field,
                    86.0,
                    cx,
                ))
                .child(
                    div()
                        .id(("pt-slot-dec", lane_idx * 10 + slot_code))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x181a1e))
                        .border_1()
                        .border_color(rgb(0x2b2f38))
                        .hover(|s| s.bg(rgb(0x22252b)))
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.step_register_field(start_field, -1, cx);
                            window.focus(&this.focus_handle, cx);
                        }))
                        .child("−"),
                )
                .child(
                    div()
                        .id(("pt-slot-inc", lane_idx * 10 + slot_code))
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x181a1e))
                        .border_1()
                        .border_color(rgb(0x2b2f38))
                        .hover(|s| s.bg(rgb(0x22252b)))
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.step_register_field(start_field, 1, cx);
                            window.focus(&this.focus_handle, cx);
                        }))
                        .child("+"),
                )
                .child(
                    div()
                        .flex_1()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x131519))
                        .border_1()
                        .border_color(rgb(0x22252b))
                        .text_xs()
                        .text_color(probe_color)
                        .overflow_hidden()
                        .child(if override_cnt > 0 && start_str.trim().is_empty() {
                            format!("已手写 {}/{}", override_cnt, count)
                        } else {
                            probe_text
                        }),
                )
                .child(
                    dark_btn(
                        ("pt-slot-exp", lane_idx * 10 + slot_code),
                        if expanded {
                            "收起".to_string()
                        } else if override_cnt > 0 {
                            format!("逐点*{}", override_cnt)
                        } else {
                            format!("逐点({})", count)
                        },
                        if expanded || override_cnt > 0 {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Ghost
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let key = (lane_idx, slot_kind);
                        if !this.expanded_slots.remove(&key) {
                            this.expanded_slots.insert(key);
                        }
                        cx.notify();
                    })),
                ),
        );

    if expanded {
        let mut rows = div()
            .flex()
            .flex_col()
            .gap_1()
            .pl_2()
            .py_1()
            .border_l_1()
            .border_color(rgb(0x333740));

        if override_cnt > 0 {
            rows = rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(
                        div()
                            .text_color(rgb(0x9ad4ce))
                            .child(format!("已自定义 {} 个点位寄存器号", override_cnt)),
                    )
                    .child(
                        dark_btn(
                            ("pt-slot-clr", lane_idx * 10 + slot_code),
                            "清空自定义",
                            BtnStyle::Ghost,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                l.overrides_for_mut(slot_kind).clear();
                            }
                            this.editing_field = None;
                            this.sync_wizard_probe(cx);
                            cx.notify();
                        })),
                    ),
            );
        }

        for idx in 1..=count {
            let eff_addr = lane.effective_point_addr(slot_kind, idx);
            let is_overridden = overrides
                .get(&idx)
                .is_some_and(|v| !v.trim().is_empty());
            let (p_text, p_color) = format_live_probe(&eff_addr, true, frame);
            let field = EditField::WizPointAddr(lane_idx, slot_kind, idx);
            let active = app.editing_field == Some(field);
            let display = if active {
                let raw = overrides.get(&idx).map(|s| s.as_str()).unwrap_or("");
                format!("{}|", raw)
            } else if eff_addr.is_empty() {
                "40020:0".to_string()
            } else {
                eff_addr.clone()
            };
            let seed_addr = eff_addr.clone();

            rows = rows.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .w(px(46.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(if is_overridden {
                                rgb(0xfbbf24)
                            } else {
                                rgb(0x9ea4b0)
                            })
                            .child(format!("{}#{}", idx, unit)),
                    )
                    .child(
                        div()
                            .id((
                                "pt-cell",
                                lane_idx * 1000 + slot_code * 100 + idx as usize,
                            ))
                            .w(px(84.0))
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(0x181a1e))
                            .border_1()
                            .border_color(if active {
                                rgb(0x79c0b8)
                            } else if is_overridden {
                                rgb(0xf59e0b)
                            } else {
                                rgb(0x333740)
                            })
                            .text_xs()
                            .text_color(if eff_addr.is_empty() && !active {
                                rgb(0x6e7582)
                            } else {
                                rgb(0xf3f4f6)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                    l.overrides_for_mut(slot_kind)
                                        .entry(idx)
                                        .or_insert_with(|| seed_addr.clone());
                                }
                                this.editing_field = Some(field);
                                this.ime_marked_range = None;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(display),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(p_color)
                            .overflow_hidden()
                            .child(p_text),
                    ),
            );
        }
        group = group.child(rows);
    }

    group
}

fn drawer_int_addr_row(
    app: &PulseScopeApp,
    label: &'static str,
    id: (&'static str, usize),
    placeholder: &'static str,
    field: EditField,
    addr_str: &str,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let is_bit = addr_str.contains(':') || placeholder.contains(':');
    let (probe_text, probe_color) = format_live_probe(addr_str, is_bit, frame);
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(
            div()
                .w(px(72.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(0x9ea4b0))
                .child(label),
        )
        .child(drawer_input(app, id, placeholder, field, 86.0, cx))
        .child(
            div()
                .id(("pt-int-dec", id.1 * 100 + id.0.len()))
                .px_1()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x181a1e))
                .border_1()
                .border_color(rgb(0x2b2f38))
                .hover(|s| s.bg(rgb(0x22252b)))
                .text_xs()
                .text_color(rgb(0x9ea4b0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.step_register_field(field, -1, cx);
                    window.focus(&this.focus_handle, cx);
                }))
                .child("−"),
        )
        .child(
            div()
                .id(("pt-int-inc", id.1 * 100 + id.0.len()))
                .px_1()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x181a1e))
                .border_1()
                .border_color(rgb(0x2b2f38))
                .hover(|s| s.bg(rgb(0x22252b)))
                .text_xs()
                .text_color(rgb(0x9ea4b0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.step_register_field(field, 1, cx);
                    window.focus(&this.focus_handle, cx);
                }))
                .child("+"),
        )
        .child(
            div()
                .flex_1()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x131519))
                .border_1()
                .border_color(rgb(0x22252b))
                .text_xs()
                .text_color(probe_color)
                .overflow_hidden()
                .child(probe_text),
        )
}

fn drawer_input(
    app: &PulseScopeApp,
    id: (&'static str, usize),
    placeholder: &'static str,
    field: EditField,
    width: f32,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let active = app.editing_field == Some(field);
    let raw = app.field_value(field).unwrap_or("");
    let raw_empty = raw.is_empty();
    let display = if active {
        format!("{}|", raw)
    } else if raw_empty {
        placeholder.to_string()
    } else {
        raw.to_string()
    };
    div()
        .id(id)
        .w(px(width))
        .flex_shrink_0()
        .px_1p5()
        .py_1()
        .rounded_md()
        .bg(rgb(0x181a1e))
        .border_1()
        .border_color(if active { rgb(0x79c0b8) } else { rgb(0x333740) })
        .text_xs()
        .text_color(if raw_empty && !active {
            rgb(0x6e7582)
        } else {
            rgb(0xf3f4f6)
        })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.editing_field = Some(field);
            this.ime_marked_range = None;
            window.focus(&this.focus_handle, cx);
            cx.notify();
        }))
        .child(display)
}

/// 原始寄存器抽屉：默认连续读取 40001-40031（可选扩展至 40001-40301），支持「数值 / Bool」切换，
/// 并提供可选「除尘器点位」视图以免原功能丢失。
fn render_raw_registers_tab(
    app: &PulseScopeApp,
    frame: Option<&DecodedFrame>,
    probe_frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let live_frame = probe_frame.filter(|f| !f.is_preview);
    let count = app.raw_scan_count.clamp(1, crate::poller::RAW_SCAN_MAX_COUNT);
    let end_addr = RAW_SCAN_START.saturating_add(count.saturating_sub(1));
    let bool_mode = app.raw_reg_bool_mode;
    let table_only = app.raw_reg_show_table_only;

    // 顶部控制条：数据源（原始寄存器 / 除尘器点位）+ 显示模式（数值 / Bool）
    let mut toolbar = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_1p5()
        .pt_2()
        .pb_1p5()
        .border_b_1()
        .border_color(rgb(0x22252b))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn(
                                "raw-src-all",
                                "原始寄存器",
                                if !table_only {
                                    BtnStyle::Primary
                                } else {
                                    BtnStyle::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_reg_show_table_only = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            dark_btn(
                                "raw-src-table",
                                "除尘器点位",
                                if table_only {
                                    BtnStyle::Primary
                                } else {
                                    BtnStyle::Ghost
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_reg_show_table_only = true;
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn(
                                "raw-fmt-num",
                                "数值",
                                if !bool_mode {
                                    BtnStyle::Success
                                } else {
                                    BtnStyle::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_reg_bool_mode = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            dark_btn(
                                "raw-fmt-bool",
                                "Bool",
                                if bool_mode {
                                    BtnStyle::Success
                                } else {
                                    BtnStyle::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_reg_bool_mode = true;
                                cx.notify();
                            })),
                        ),
                ),
        );

    if !table_only {
        let mut range_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().text_xs().text_color(rgb(0x9ea4b0)).child("范围:"));
        for (preset_cnt, label) in [
            (31u16, "40001-40031"),
            (61u16, "..40061"),
            (101u16, "..40101"),
            (201u16, "..40201"),
            (301u16, "..40301"),
        ] {
            range_row = range_row.child(
                dark_btn(
                    ("raw-rng", preset_cnt as usize),
                    label,
                    if count == preset_cnt {
                        BtnStyle::Primary
                    } else {
                        BtnStyle::Ghost
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_raw_scan_count(preset_cnt, cx);
                })),
            );
        }
        toolbar = toolbar.child(range_row);
    }

    let mut reg_list = div()
        .id("reg-list-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap_1p5()
        .pt_2()
        .overflow_y_scroll();

    if !table_only {
        if live_frame.is_none() {
            reg_list = reg_list.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x131519))
                    .border_1()
                    .border_color(rgb(0x1e2d4a))
                    .text_xs()
                    .text_color(rgb(0x9ea4b0))
                    .child(format!(
                        "尚未连接 PLC：联机后将自动读取 {}-{} 原始 Holding Register（可随时切换数值 / Bool 显示）",
                        RAW_SCAN_START, end_addr
                    )),
            );
        }
        for offset in 0..count {
            let addr = RAW_SCAN_START.saturating_add(offset);
            let word_opt = live_frame.and_then(|f| f.registers.get(&addr).copied());
            let word = word_opt.unwrap_or(0);
            let val_text = match word_opt {
                Some(w) => format!("{} | 0x{:04X}", w, w),
                None => "--".to_string(),
            };
            let val_color = match word_opt {
                Some(w) if w != 0 => rgb(0x79c0b8),
                Some(_) => rgb(0x9ea4b0),
                None => rgb(0x6e7582),
            };

            let mut row = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .px_2()
                .py_1p5()
                .rounded_md()
                .bg(rgb(0x111214))
                .border_1()
                .border_color(if word_opt.is_some_and(|w| w != 0) {
                    rgb(0x1e3a5f)
                } else {
                    rgb(0x282b32)
                })
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .text_color(rgb(0xfbbf24))
                                .font_semibold()
                                .child(addr.to_string()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(div().text_color(val_color).child(val_text))
                                .child(
                                    div()
                                        .id(("raw-dec-minus", addr as usize))
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(rgb(0x22252b))
                                        .border_1()
                                        .border_color(rgb(0x333740))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(0x333740)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.adjust_word(addr, -1, cx);
                                        }))
                                        .child("-"),
                                )
                                .child(
                                    div()
                                        .id(("raw-dec-plus", addr as usize))
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(rgb(0x22252b))
                                        .border_1()
                                        .border_color(rgb(0x333740))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(0x333740)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.adjust_word(addr, 1, cx);
                                        }))
                                        .child("+"),
                                ),
                        ),
                );

            if bool_mode {
                let mut bits = div().flex().flex_row().flex_wrap().items_start().gap_1();
                for bit_pos in 0..16u8 {
                    let is_on = word_opt.is_some() && ((word >> bit_pos) & 1) == 1;
                    bits = bits.child(
                        div()
                            .id(("raw-bit", ((addr as usize) << 4) | (bit_pos as usize)))
                            .w(px(36.0))
                            .py_0p5()
                            .rounded_sm()
                            .text_center()
                            .text_xs()
                            .cursor_pointer()
                            .bg(if is_on { rgb(0x323741) } else { rgb(0x181a1e) })
                            .border_1()
                            .border_color(if is_on { rgb(0x79c0b8) } else { rgb(0x282b32) })
                            .text_color(if is_on { rgb(0xf3f4f6) } else { rgb(0x6e7582) })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.flip_bit(addr, bit_pos, cx);
                            }))
                            .child(format!("{}:{}", bit_pos, if is_on { 1 } else { 0 })),
                    );
                }
                row = row.child(bits);
            }
            reg_list = reg_list.child(row);
        }
    } else if let Some(frame) = frame {
        for desc in &frame.reg_descs {
            let word = frame.registers.get(&desc.addr).copied().unwrap_or(0);
            let addr = desc.addr;

            let mut row = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .p_2()
                .rounded_md()
                .bg(rgb(0x111214))
                .border_1()
                .border_color(rgb(0x282b32))
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .text_color(rgb(0xfbbf24))
                                .font_semibold()
                                .child(format!("{}  {}", desc.addr, desc.label)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(div().text_color(rgb(0x79c0b8)).child(
                                    if frame.is_preview {
                                        "--".to_string()
                                    } else {
                                        format!("{} | 0x{:04X}", word, word)
                                    },
                                ))
                                .child(
                                    div()
                                        .id(("dec-minus", addr as usize))
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(rgb(0x22252b))
                                        .border_1()
                                        .border_color(rgb(0x333740))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(0x333740)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.adjust_word(addr, -1, cx);
                                        }))
                                        .child("-"),
                                )
                                .child(
                                    div()
                                        .id(("dec-plus", addr as usize))
                                        .px_1p5()
                                        .rounded_sm()
                                        .bg(rgb(0x22252b))
                                        .border_1()
                                        .border_color(rgb(0x333740))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(0x333740)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.adjust_word(addr, 1, cx);
                                        }))
                                        .child("+"),
                                ),
                        ),
                );

            if bool_mode || desc.is_bitmap {
                let mut bits = div().flex().flex_row().flex_wrap().items_start().gap_1();
                for bit_pos in 0..16u8 {
                    let is_on = !frame.is_preview && ((word >> bit_pos) & 1) == 1;
                    bits = bits.child(
                        div()
                            .id(("bit", ((addr as usize) << 4) | (bit_pos as usize)))
                            .w(px(36.0))
                            .py_0p5()
                            .rounded_sm()
                            .text_center()
                            .text_xs()
                            .cursor_pointer()
                            .bg(if is_on { rgb(0x323741) } else { rgb(0x181a1e) })
                            .border_1()
                            .border_color(if is_on { rgb(0x79c0b8) } else { rgb(0x282b32) })
                            .text_color(if is_on { rgb(0xf3f4f6) } else { rgb(0x6e7582) })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.flip_bit(addr, bit_pos, cx);
                            }))
                            .child(format!("{}:{}", bit_pos, if is_on { 1 } else { 0 })),
                    );
                }
                row = row.child(bits);
            }
            reg_list = reg_list.child(row);
        }
    } else {
        reg_list = reg_list.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(0x111214))
                .text_xs()
                .text_color(rgb(0x6e7582))
                .child("尚未应用除尘器点表；可切回「原始寄存器」直接监控原始 Holding Register。"),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .child(toolbar)
        .child(reg_list)
}
