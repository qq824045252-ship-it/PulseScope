use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::excel::parse_address_cell;
use crate::model::{DecodedFrame, PoppetPolarity};
use crate::ui::{BtnStyle, EditField, PulseScopeApp, dark_btn};
use crate::wizard::{
    ChamberSignalKind, CleaningMode, PoppetActionKind, PoppetStatusKind, PulseSignalKind,
    WizardLaneConfig,
};

fn format_live_probe(
    addr_str: &str,
    is_bit: bool,
    frame: Option<&DecodedFrame>,
) -> (String, Rgba) {
    let Some(frame) = frame else {
        return ("未连接".into(), rgb(0x64748b));
    };
    if frame.is_preview {
        return ("未连接".into(), rgb(0x64748b));
    }
    let trimmed = addr_str.trim();
    if trimmed.is_empty() {
        return ("待填地址".into(), rgb(0x64748b));
    }
    let Some((addr, bit)) = parse_address_cell(trimmed) else {
        return ("地址格式有误".into(), rgb(0xf43f5e));
    };
    if addr < 40001 {
        return (format!("R{} 需 ≥ 40001", addr), rgb(0xf43f5e));
    }
    let Some(&word) = frame.registers.get(&addr) else {
        return (format!("R{} 未读到", addr), rgb(0xf59e0b));
    };
    if is_bit {
        let b = bit.unwrap_or(0);
        let val = (word >> b) & 1;
        let color = if val == 1 { rgb(0x34d399) } else { rgb(0x94a3b8) };
        (format!("R{}:{} = {} (0x{:04X})", addr, b, val, word), color)
    } else {
        let color = if word > 0 { rgb(0x38bdf8) } else { rgb(0x94a3b8) };
        (format!("R{} = {} (0x{:04X})", addr, word, word), color)
    }
}

fn render_live_changes_banner(frame: Option<&DecodedFrame>) -> Option<Div> {
    let frame = frame?;
    if frame.is_preview || frame.registers.is_empty() {
        return None;
    }

    let mut changed: Vec<String> = frame
        .registers
        .iter()
        .filter_map(|(&addr, &val)| {
            let prev = frame.prev_registers.get(&addr).copied().unwrap_or(0);
            if prev != val {
                Some(format!("R{}={} (0x{:04X})", addr, val, val))
            } else {
                None
            }
        })
        .take(6)
        .collect();

    let (badge, text) = if !changed.is_empty() {
        ("实时变化", changed.join(" · "))
    } else {
        changed = frame
            .registers
            .iter()
            .filter(|&(_, &val)| val != 0)
            .take(6)
            .map(|(&addr, &val)| format!("R{}={} (0x{:04X})", addr, val, val))
            .collect();
        if !changed.is_empty() {
            ("非零寄存器", changed.join(" · "))
        } else {
            (
                "已连接",
                "当前采集寄存器均为 0，等待 PLC 喷吹动作即可在此对照变化地址".into(),
            )
        }
    };

    Some(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .rounded_md()
            .bg(rgb(0x0b1221))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .text_xs()
            .child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(0x064e3b))
                    .border_1()
                    .border_color(rgb(0x10b981))
                    .text_color(rgb(0xd1fae5))
                    .child(badge),
            )
            .child(div().text_color(rgb(0xcbd5e1)).child(text)),
    )
}

fn render_wiz_input(
    app: &PulseScopeApp,
    id: impl Into<ElementId>,
    placeholder: &str,
    field: EditField,
    width_px: f32,
    cx: &mut Context<PulseScopeApp>,
) -> Stateful<Div> {
    let active = app.editing_field == Some(field);
    let raw = app.field_value(field).unwrap_or("");
    let is_placeholder = raw.is_empty() && !active;
    let display = if active {
        format!("{}|", raw)
    } else if raw.is_empty() {
        placeholder.to_string()
    } else {
        raw.to_string()
    };

    div()
        .id(id)
        .w(px(width_px))
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x0b0f17))
        .border_1()
        .border_color(if active { rgb(0x38bdf8) } else { rgb(0x334155) })
        .text_xs()
        .text_color(if is_placeholder { rgb(0x475569) } else { rgb(0xf8fafc) })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.editing_field = Some(field);
            window.focus(&this.focus_handle, cx);
            cx.notify();
        }))
        .child(display)
}

fn render_addr_probe_row(
    app: &PulseScopeApp,
    id: impl Into<ElementId>,
    label: &str,
    placeholder: &str,
    field: EditField,
    is_bit: bool,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> Div {
    let raw = app.field_value(field).unwrap_or("");
    let (probe_text, probe_color) = format_live_probe(raw, is_bit, frame);

    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(136.0))
                .text_xs()
                .text_color(rgb(0x94a3b8))
                .child(label.to_string()),
        )
        .child(render_wiz_input(app, id, placeholder, field, 116.0, cx))
        .child(
            div()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x0f172a))
                .border_1()
                .border_color(rgb(0x1e293b))
                .text_xs()
                .text_color(probe_color)
                .child(probe_text),
        )
}

fn render_step1(app: &PulseScopeApp, cx: &mut Context<PulseScopeApp>) -> Div {
    let lane_count = app.wizard_profile.lanes.len();
    let uniform_mode = app.wizard_profile.uniform_mode;
    let first_mode = app
        .wizard_profile
        .lanes
        .first()
        .map(|l| l.mode)
        .unwrap_or(CleaningMode::Offline);

    let mut content = div().flex().flex_col().gap_3();

    // 1. 路数选择（单路 / 双路 / 多路）
    content = content.child(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(rgb(0x0f172a))
            .border_1()
            .border_color(rgb(0x1e293b))
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(rgb(0xe2e8f0))
                    .child("1. 选择清灰路数（单路 / 双路 / 多路）"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        dark_btn(
                            "wiz-lanes-1",
                            "单路 (1)",
                            if lane_count == 1 { BtnStyle::Primary } else { BtnStyle::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.wizard_profile.set_lane_count(1);
                            this.wizard_lane_idx = 0;
                            this.editing_field = None;
                            this.wizard_error = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn(
                            "wiz-lanes-2",
                            "双路 (2)",
                            if lane_count == 2 { BtnStyle::Primary } else { BtnStyle::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.wizard_profile.set_lane_count(2);
                            this.wizard_lane_idx = this.wizard_lane_idx.min(1);
                            this.editing_field = None;
                            this.wizard_error = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn(
                            "wiz-lanes-multi",
                            if lane_count >= 3 {
                                format!("多路 ({})", lane_count)
                            } else {
                                "多路 (3~8)".into()
                            },
                            if lane_count >= 3 { BtnStyle::Primary } else { BtnStyle::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let next = if this.wizard_profile.lanes.len() >= 3 {
                                this.wizard_profile.lanes.len()
                            } else {
                                3
                            };
                            this.wizard_profile.set_lane_count(next);
                            this.editing_field = None;
                            this.wizard_error = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .child(
                                dark_btn("wiz-lanes-dec", " - ", BtnStyle::Ghost).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let cur = this.wizard_profile.lanes.len();
                                        if cur > 1 {
                                            this.wizard_profile.set_lane_count(cur - 1);
                                            this.wizard_lane_idx = this
                                                .wizard_lane_idx
                                                .min(this.wizard_profile.lanes.len() - 1);
                                            this.editing_field = None;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .text_xs()
                                    .text_color(rgb(0xcbd5e1))
                                    .child(format!("{} 路", lane_count)),
                            )
                            .child(
                                dark_btn("wiz-lanes-inc", " + ", BtnStyle::Ghost).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let cur = this.wizard_profile.lanes.len();
                                        if cur < 8 {
                                            this.wizard_profile.set_lane_count(cur + 1);
                                            this.editing_field = None;
                                            cx.notify();
                                        }
                                    }),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("所有箱体按单一队列顺序喷吹选「单路」；两路独立/并列队列选「双路」；每路拥有独立示意图与时序统计。"),
            ),
    );

    // 2. 离线 / 在线模式选择
    let mut mode_box = div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(0x0f172a))
        .border_1()
        .border_color(rgb(0x1e293b))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0xe2e8f0))
                        .child("2. 选择清灰工艺模式（离线 / 在线）"),
                )
                .children((lane_count > 1).then(|| {
                    dark_btn(
                        "wiz-uniform-toggle",
                        if uniform_mode {
                            "各路模式相同: 开"
                        } else {
                            "各路模式相同: 关 (逐路独立)"
                        },
                        if uniform_mode { BtnStyle::Primary } else { BtnStyle::Normal },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wizard_profile.uniform_mode = !this.wizard_profile.uniform_mode;
                        if this.wizard_profile.uniform_mode {
                            let m = this
                                .wizard_profile
                                .lanes
                                .first()
                                .map(|l| l.mode)
                                .unwrap_or(CleaningMode::Offline);
                            this.wizard_profile.set_all_lanes_mode(m);
                        }
                        cx.notify();
                    }))
                })),
        );

    if uniform_mode || lane_count == 1 {
        mode_box = mode_box.child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(
                    dark_btn(
                        "wiz-mode-offline",
                        "离线除尘器（含提升阀动作信号）",
                        if first_mode == CleaningMode::Offline {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wizard_profile.set_all_lanes_mode(CleaningMode::Offline);
                        this.wizard_error = None;
                        cx.notify();
                    })),
                )
                .child(
                    dark_btn(
                        "wiz-mode-online",
                        "在线除尘器（箱体号 + 脉冲阀）",
                        if first_mode == CleaningMode::Online {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wizard_profile.set_all_lanes_mode(CleaningMode::Online);
                        this.wizard_error = None;
                        cx.notify();
                    })),
                ),
        );
    }

    mode_box = mode_box.child(
        div()
            .text_xs()
            .text_color(rgb(0x64748b))
            .child("通用点表不区分在线/离线，模式由此处显式决定；离线设备若带提升阀常开在线运行，可直接选「在线除尘器」关闭联锁告警。"),
    );

    content = content.child(mode_box);

    // 3. 各路名称与独立模式列表
    let mut lane_rows = div()
        .flex()
        .flex_col()
        .gap_1p5()
        .p_3()
        .rounded_md()
        .bg(rgb(0x0f172a))
        .border_1()
        .border_color(rgb(0x1e293b))
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(rgb(0xe2e8f0))
                .child("3. 各路命名与配置"),
        );

    for (idx, lane) in app.wizard_profile.lanes.iter().enumerate() {
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(54.0))
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .child(format!("第 {} 路", idx + 1)),
            )
            .child(render_wiz_input(
                app,
                ("wiz-lane-name", idx),
                "通道名称",
                EditField::WizLaneName(idx),
                140.0,
                cx,
            ));

        if !uniform_mode && lane_count > 1 {
            row = row
                .child(
                    dark_btn(
                        ("wiz-lane-off", idx),
                        "离线",
                        if lane.mode == CleaningMode::Offline {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wizard_profile.set_lane_mode(idx, CleaningMode::Offline);
                        cx.notify();
                    })),
                )
                .child(
                    dark_btn(
                        ("wiz-lane-on", idx),
                        "在线",
                        if lane.mode == CleaningMode::Online {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wizard_profile.set_lane_mode(idx, CleaningMode::Online);
                        cx.notify();
                    })),
                );
        } else {
            row = row.child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(0x1e293b))
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .child(lane.mode.label()),
            );
        }

        lane_rows = lane_rows.child(row);
    }

    content.child(lane_rows)
}

fn render_pulse_card(
    app: &PulseScopeApp,
    lane_idx: usize,
    lane: &WizardLaneConfig,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> Div {
    let pulse_is_bit = lane.pulse_kind != PulseSignalKind::IntIndex;
    let pulse_placeholder = match lane.pulse_kind {
        PulseSignalKind::IntIndex => "如 40015",
        PulseSignalKind::SharedBitmap => "如 40028:0",
        PulseSignalKind::MatrixBitmap => "如 40028:0",
    };

    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_md()
        .bg(rgb(0x0f172a))
        .border_1()
        .border_color(rgb(0x1e293b))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0xe2e8f0))
                        .child("脉冲阀喷吹信号"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .children(
                            [
                                PulseSignalKind::IntIndex,
                                PulseSignalKind::SharedBitmap,
                                PulseSignalKind::MatrixBitmap,
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(k_idx, kind)| {
                                let active = lane.pulse_kind == kind;
                                dark_btn(
                                    ("wiz-pulse-kind", lane_idx * 10 + k_idx),
                                    kind.label(),
                                    if active { BtnStyle::Primary } else { BtnStyle::Normal },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                        l.pulse_kind = kind;
                                    }
                                    this.wizard_error = None;
                                    cx.notify();
                                }))
                            }),
                        ),
                ),
        )
        .child(render_addr_probe_row(
            app,
            ("wiz-pulse-addr", lane_idx),
            "脉冲阀起始地址",
            pulse_placeholder,
            EditField::WizPulseAddr(lane_idx),
            pulse_is_bit,
            frame,
            cx,
        ))
}

fn render_step2(
    app: &PulseScopeApp,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> Div {
    let lane_count = app.wizard_profile.lanes.len();
    let lane_idx = app.wizard_lane_idx.min(lane_count.saturating_sub(1));
    let Some(lane) = app.wizard_profile.lanes.get(lane_idx) else {
        return div().text_xs().text_color(rgb(0x94a3b8)).child("无可用通道");
    };

    let has_dict = app.point_dict.is_some() || !app.table.is_empty();

    let mut top_row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2();

    let mut lane_tabs = div().flex().flex_row().flex_wrap().items_center().gap_1p5();
    for (idx, l) in app.wizard_profile.lanes.iter().enumerate() {
        let active = idx == lane_idx;
        let short_mode = match l.mode {
            CleaningMode::Offline => "离线",
            CleaningMode::Online => "在线",
        };
        lane_tabs = lane_tabs.child(
            dark_btn(
                ("wiz-lane-tab", idx),
                format!("{} ({})", l.name, short_mode),
                if active { BtnStyle::Primary } else { BtnStyle::Normal },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.wizard_lane_idx = idx;
                this.editing_field = None;
                cx.notify();
            })),
        );
    }

    let mut dict_btns = div().flex().flex_row().items_center().gap_1p5();
    if has_dict {
        dict_btns = dict_btns.child(
            dark_btn("wiz-prefill-dict", "从点表字典预填", BtnStyle::Success).on_click(
                cx.listener(|this, _, _, cx| {
                    this.prefill_wizard_from_dict(cx);
                }),
            ),
        );
    }
    dict_btns = dict_btns.child(
        dark_btn("wiz-import-dict", "导入点表字典 (.xlsx)", BtnStyle::Ghost).on_click(
            cx.listener(|this, _, _, cx| {
                this.import_excel_for_wizard(cx);
            }),
        ),
    );

    top_row = top_row.child(lane_tabs).child(dict_btns);

    let mut content = div().flex().flex_col().gap_2p5().child(top_row);

    if let Some(banner) = render_live_changes_banner(frame) {
        content = content.child(banner);
    }

    // 规模参数（箱数 × 阀数）
    content = content.child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(0x0f172a))
            .border_1()
            .border_color(rgb(0x1e293b))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(div().text_xs().text_color(rgb(0x94a3b8)).child("箱体数量"))
                    .child(render_wiz_input(
                        app,
                        ("wiz-ch-cnt", lane_idx),
                        "12",
                        EditField::WizChamberCount(lane_idx),
                        60.0,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(div().text_xs().text_color(rgb(0x94a3b8)).child("每箱脉冲阀数"))
                    .child(render_wiz_input(
                        app,
                        ("wiz-vl-cnt", lane_idx),
                        "13",
                        EditField::WizValveCount(lane_idx),
                        60.0,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("Bool 位点格式: 寄存器:位号（如 40020:0）；Int 寄存器直接填地址（如 40015）；均为 40001-based"),
            ),
    );

    match lane.mode {
        CleaningMode::Offline => {
            // 提升阀动作信号
            let mut action_card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgb(0x0f172a))
                .border_1()
                .border_color(rgb(0x1e293b))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe2e8f0))
                                .child("提升阀动作信号 (Bool · 必填)"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    dark_btn(
                                        ("wiz-act-single", lane_idx),
                                        PoppetActionKind::SingleBit.label(),
                                        if lane.poppet_action_kind == PoppetActionKind::SingleBit {
                                            BtnStyle::Primary
                                        } else {
                                            BtnStyle::Normal
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_action_kind = PoppetActionKind::SingleBit;
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn(
                                        ("wiz-act-dual", lane_idx),
                                        PoppetActionKind::DualBit.label(),
                                        if lane.poppet_action_kind == PoppetActionKind::DualBit {
                                            BtnStyle::Primary
                                        } else {
                                            BtnStyle::Normal
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_action_kind = PoppetActionKind::DualBit;
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn(
                                        ("wiz-pol-close", lane_idx),
                                        "得电=关闭",
                                        if lane.poppet_polarity == PoppetPolarity::EnergizeToClose {
                                            BtnStyle::Success
                                        } else {
                                            BtnStyle::Ghost
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_polarity = PoppetPolarity::EnergizeToClose;
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn(
                                        ("wiz-pol-open", lane_idx),
                                        "得电=打开 (反向)",
                                        if lane.poppet_polarity == PoppetPolarity::EnergizeToOpen {
                                            BtnStyle::Success
                                        } else {
                                            BtnStyle::Ghost
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_polarity = PoppetPolarity::EnergizeToOpen;
                                        }
                                        cx.notify();
                                    })),
                                ),
                        ),
                )
                .child(render_addr_probe_row(
                    app,
                    ("wiz-pop-on", lane_idx),
                    if lane.poppet_action_kind == PoppetActionKind::DualBit {
                        "得电动作起始地址"
                    } else {
                        "动作信号起始地址"
                    },
                    "如 40020:0",
                    EditField::WizPoppetOnAddr(lane_idx),
                    true,
                    frame,
                    cx,
                ));

            if lane.poppet_action_kind == PoppetActionKind::DualBit {
                action_card = action_card.child(render_addr_probe_row(
                    app,
                    ("wiz-pop-off", lane_idx),
                    "失电复位起始地址",
                    "如 40024:0",
                    EditField::WizPoppetOffAddr(lane_idx),
                    true,
                    frame,
                    cx,
                ));
            }
            content = content.child(action_card);

            // 提升阀状态信号（限位）
            let mut status_card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgb(0x0f172a))
                .border_1()
                .border_color(rgb(0x1e293b))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe2e8f0))
                                .child("提升阀状态信号 (限位 Bool · 可选)"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_1()
                                .children(
                                    [
                                        PoppetStatusKind::None,
                                        PoppetStatusKind::SingleCloseLimit,
                                        PoppetStatusKind::DualLimit,
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(k_idx, kind)| {
                                        let active = lane.poppet_status_kind == kind;
                                        dark_btn(
                                            ("wiz-st-kind", lane_idx * 10 + k_idx),
                                            kind.label(),
                                            if active { BtnStyle::Primary } else { BtnStyle::Normal },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(l) =
                                                this.wizard_profile.lanes.get_mut(lane_idx)
                                            {
                                                l.poppet_status_kind = kind;
                                            }
                                            cx.notify();
                                        }))
                                    }),
                                ),
                        ),
                );

            if lane.poppet_status_kind == PoppetStatusKind::DualLimit {
                status_card = status_card.child(render_addr_probe_row(
                    app,
                    ("wiz-pop-open", lane_idx),
                    "开到位起始地址",
                    "如 40022:0",
                    EditField::WizPoppetOpenAddr(lane_idx),
                    true,
                    frame,
                    cx,
                ));
            }
            if lane.poppet_status_kind != PoppetStatusKind::None {
                status_card = status_card
                    .child(render_addr_probe_row(
                        app,
                        ("wiz-pop-close", lane_idx),
                        "关到位起始地址",
                        "如 40023:0",
                        EditField::WizPoppetCloseAddr(lane_idx),
                        true,
                        frame,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(136.0))
                                    .text_xs()
                                    .text_color(rgb(0x94a3b8))
                                    .child("动作/限位宽限 (ms)"),
                            )
                            .child(render_wiz_input(
                                app,
                                ("wiz-mismatch-ms", lane_idx),
                                "3000",
                                EditField::WizMismatchMs(lane_idx),
                                80.0,
                                cx,
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x64748b))
                                    .child("动作与限位同时存在时并列展示，超出宽限仍不一致才告警"),
                            ),
                    );
            }
            content = content.child(status_card);
            content = content.child(render_pulse_card(app, lane_idx, lane, frame, cx));
        }
        CleaningMode::Online => {
            // 箱体号信号
            let mut ch_card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgb(0x0f172a))
                .border_1()
                .border_color(rgb(0x1e293b))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe2e8f0))
                                .child("箱体号信号"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_1()
                                .children(
                                    [
                                        ChamberSignalKind::IntIndex,
                                        ChamberSignalKind::Bitmap,
                                        ChamberSignalKind::None,
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(k_idx, kind)| {
                                        let active = lane.chamber_kind == kind;
                                        dark_btn(
                                            ("wiz-ch-kind", lane_idx * 10 + k_idx),
                                            kind.label(),
                                            if active { BtnStyle::Primary } else { BtnStyle::Normal },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(l) =
                                                this.wizard_profile.lanes.get_mut(lane_idx)
                                            {
                                                l.chamber_kind = kind;
                                                if kind == ChamberSignalKind::None {
                                                    l.pulse_kind = PulseSignalKind::MatrixBitmap;
                                                }
                                            }
                                            this.wizard_error = None;
                                            cx.notify();
                                        }))
                                    }),
                                ),
                        ),
                );

            if lane.chamber_kind != ChamberSignalKind::None {
                let is_bit = lane.chamber_kind == ChamberSignalKind::Bitmap;
                ch_card = ch_card.child(render_addr_probe_row(
                    app,
                    ("wiz-ch-addr", lane_idx),
                    if is_bit {
                        "箱体号 Bool 起始地址"
                    } else {
                        "箱体号 Int 寄存器"
                    },
                    if is_bit { "如 40032:0" } else { "如 40009" },
                    EditField::WizChamberAddr(lane_idx),
                    is_bit,
                    frame,
                    cx,
                ));
            } else {
                ch_card = ch_card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child("无箱体号时，下方脉冲阀将使用独立阀位 Bool 矩阵（N箱 × M阀）。"),
                );
            }

            content = content.child(ch_card);
            content = content.child(render_pulse_card(app, lane_idx, lane, frame, cx));
        }
    }

    content
}

fn render_step3(
    app: &PulseScopeApp,
    frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> Div {
    let summary_parts: Vec<String> = app
        .wizard_profile
        .lanes
        .iter()
        .map(|l| {
            let m = match l.mode {
                CleaningMode::Offline => "离线",
                CleaningMode::Online => "在线",
            };
            format!("{} ({} · {}箱×{}阀)", l.name, m, l.chamber_count, l.valve_count)
        })
        .collect();

    let mut analog_list = div()
        .flex()
        .flex_col()
        .gap_1p5()
        .p_3()
        .rounded_md()
        .bg(rgb(0x0f172a))
        .border_1()
        .border_color(rgb(0x1e293b))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0xe2e8f0))
                        .child("工艺模拟量（可选 · 留空则忽略）"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x64748b))
                                .child("地址为 Holding Register (≥ 40001)"),
                        )
                        .child(
                            dark_btn("wiz-ana-add", "+ 新增模拟量", BtnStyle::Normal).on_click(
                                cx.listener(|this, _, _, cx| {
                                    let next_no = this.wizard_profile.analogs.len() + 1;
                                    this.wizard_profile.analogs.push(
                                        crate::wizard::WizardAnalogItem {
                                            name: format!("模拟量 {}", next_no),
                                            addr: String::new(),
                                            enabled: true,
                                        },
                                    );
                                    this.wizard_error = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        );

    for (idx, item) in app.wizard_profile.analogs.iter().enumerate() {
        let (probe_text, probe_color) = format_live_probe(&item.addr, false, frame);
        analog_list = analog_list.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    dark_btn(
                        ("wiz-ana-en", idx),
                        if item.enabled { "已启用" } else { "未启用" },
                        if item.enabled { BtnStyle::Success } else { BtnStyle::Ghost },
                    )
                    .w(px(64.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(a) = this.wizard_profile.analogs.get_mut(idx) {
                            a.enabled = !a.enabled;
                        }
                        this.sync_wizard_probe(cx);
                        cx.notify();
                    })),
                )
                .child(render_wiz_input(
                    app,
                    ("wiz-ana-name", idx),
                    "点位名称",
                    EditField::WizAnalogName(idx),
                    112.0,
                    cx,
                ))
                .child(render_wiz_input(
                    app,
                    ("wiz-ana-addr", idx),
                    "如 40001",
                    EditField::WizAnalogAddr(idx),
                    92.0,
                    cx,
                ))
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x0b0f17))
                        .border_1()
                        .border_color(rgb(0x1e293b))
                        .text_xs()
                        .text_color(probe_color)
                        .child(probe_text),
                )
                .child(
                    dark_btn(("wiz-ana-del", idx), "×", BtnStyle::Ghost).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if idx < this.wizard_profile.analogs.len() {
                                this.wizard_profile.analogs.remove(idx);
                                this.editing_field = None;
                                this.wizard_error = None;
                                this.sync_wizard_probe(cx);
                                cx.notify();
                            }
                        },
                    )),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded_md()
                .bg(rgb(0x0b1221))
                .border_1()
                .border_color(rgb(0x1e2d4a))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x7dd3fc))
                        .child(format!("配置概览（共 {} 路）", app.wizard_profile.lanes.len())),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xcbd5e1))
                        .child(summary_parts.join("  /  ")),
                ),
        )
        .child(analog_list)
}

/// 方案 B 三步紧凑引导配置浮层
pub fn render_wizard_modal(
    app: &PulseScopeApp,
    active_frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> AnyElement {
    let step = app.wizard_step.min(2);
    let step_titles = [
        "① 路数与模式",
        "② 信号与寄存器核对",
        "③ 模拟量与确认",
    ];

    let step_tabs = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .children(step_titles.into_iter().enumerate().map(|(idx, title)| {
            dark_btn(
                ("wiz-step-tab", idx),
                title,
                if idx == step { BtnStyle::Primary } else { BtnStyle::Ghost },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.wizard_step = idx;
                this.editing_field = None;
                this.wizard_error = None;
                cx.notify();
            }))
        }));

    let mut scroll_body = div()
        .id("wizard-modal-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .max_h(px(540.0))
        .p_4()
        .gap_3()
        .overflow_y_scroll();

    scroll_body = match step {
        0 => scroll_body.child(render_step1(app, cx)),
        1 => scroll_body.child(render_step2(app, active_frame, cx)),
        _ => scroll_body.child(render_step3(app, active_frame, cx)),
    };

    if let Some(err) = app.wizard_error.as_deref() {
        scroll_body = scroll_body.child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(0x4c0519))
                .border_1()
                .border_color(rgb(0xf43f5e))
                .text_xs()
                .text_color(rgb(0xfecdd3))
                .child(err.to_string()),
        );
    }

    let mut right_actions = div().flex().flex_row().items_center().gap_2();
    if step > 0 {
        right_actions = right_actions.child(
            dark_btn("wiz-prev", "上一步", BtnStyle::Normal).on_click(cx.listener(
                |this, _, _, cx| {
                    this.wizard_step = this.wizard_step.saturating_sub(1);
                    this.editing_field = None;
                    this.wizard_error = None;
                    cx.notify();
                },
            )),
        );
    }
    if step < 2 {
        right_actions = right_actions.child(
            dark_btn("wiz-next", "下一步", BtnStyle::Primary).on_click(cx.listener(
                |this, _, _, cx| {
                    this.wizard_step = (this.wizard_step + 1).min(2);
                    this.editing_field = None;
                    this.wizard_error = None;
                    cx.notify();
                },
            )),
        );
    } else {
        right_actions = right_actions.child(
            dark_btn("wiz-apply", "完成并应用", BtnStyle::Success).on_click(cx.listener(
                |this, _, _, cx| {
                    this.apply_wizard_profile(cx);
                },
            )),
        );
    }

    div()
        .id("wizard-modal-mask")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x020617cc))
        .child(
            div()
                .flex()
                .flex_col()
                .w(px(760.0))
                .max_w(px(820.0))
                .rounded_lg()
                .bg(rgb(0x111827))
                .border_1()
                .border_color(rgb(0x334155))
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_4()
                        .py_3()
                        .bg(rgb(0x0f172a))
                        .border_b_1()
                        .border_color(rgb(0x1e293b))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .child(div().text_sm().font_semibold().child("除尘器配置引导"))
                                .child(step_tabs),
                        )
                        .child(
                            dark_btn("wiz-close-x", "关闭", BtnStyle::Ghost).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.close_wizard(cx);
                                },
                            )),
                        ),
                )
                .child(scroll_body)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_4()
                        .py_3()
                        .bg(rgb(0x0f172a))
                        .border_t_1()
                        .border_color(rgb(0x1e293b))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    dark_btn("wiz-load-json", "载入方案 (.json)", BtnStyle::Ghost)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.load_wizard_json(cx);
                                        })),
                                )
                                .child(
                                    dark_btn("wiz-save-json", "另存为方案 (.json)", BtnStyle::Ghost)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_wizard_json(cx);
                                        })),
                                )
                                .child(
                                    dark_btn("wiz-save-xlsx", "另存为点表 (.xlsx)", BtnStyle::Normal)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_wizard_xlsx(cx);
                                        })),
                                ),
                        )
                        .child(right_actions),
                ),
        )
        .into_any_element()
}
