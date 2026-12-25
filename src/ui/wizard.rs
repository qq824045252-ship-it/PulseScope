use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::excel::parse_address_cell;
use crate::recorder::{pulsescope_projects_root, sanitize_project_name};
use crate::model::{DecodedFrame, PoppetPolarity};
use crate::ui::{BtnStyle, EditField, PulseScopeApp, dark_btn};
use crate::wizard::{
    ChamberSignalKind, CleaningMode, PoppetActionKind, PoppetStatusKind, PulseSignalKind,
    WizardLaneConfig,
};

pub(crate) fn format_live_probe(
    addr_str: &str,
    is_bit: bool,
    frame: Option<&DecodedFrame>,
) -> (String, Rgba) {
    let Some(frame) = frame else {
        return ("未连接".into(), rgb(0x6e7582));
    };
    if frame.is_preview {
        return ("未连接".into(), rgb(0x6e7582));
    }
    let trimmed = addr_str.trim();
    if trimmed.is_empty() {
        return ("待填地址".into(), rgb(0x6e7582));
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
        if let Some(b) = bit {
            let val = (word >> b) & 1;
            let color = if val == 1 { rgb(0x34d399) } else { rgb(0x9ea4b0) };
            (format!("R{}:{} = {} (0x{:04X})", addr, b, val, word), color)
        } else {
            let color = if word > 0 { rgb(0x34d399) } else { rgb(0x9ea4b0) };
            (format!("R{} = {} (0x{:04X})", addr, word, word), color)
        }
    } else {
        let color = if word > 0 { rgb(0x79c0b8) } else { rgb(0x9ea4b0) };
        (format!("R{} = {} (0x{:04X})", addr, word, word), color)
    }
}

fn render_wiz_input(
    app: &PulseScopeApp,
    id: impl Into<ElementId>,
    placeholder: &str,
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
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(0x111214))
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

fn render_step1(app: &PulseScopeApp, cx: &mut Context<PulseScopeApp>) -> Div {
    let profile = &app.wizard_profile;
    let lane_count = profile.lanes.len();
    // 单路清灰不存在「全部路 / 逐路独立」之分，始终按统一模式呈现
    let single_lane = lane_count <= 1;
    let uniform = profile.uniform_mode || single_lane;
    let all_mode = profile
        .lanes
        .first()
        .map(|l| l.mode)
        .unwrap_or(CleaningMode::Offline);

    let lane_preset = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            dark_btn(
                "wiz-lane-1",
                "单路清灰",
                if lane_count == 1 {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.wizard_profile.set_lane_count(1);
                this.wizard_lane_idx = 0;
                this.wizard_error = None;
                cx.notify();
            })),
        )
        .child(
            dark_btn(
                "wiz-lane-2",
                "双路清灰",
                if lane_count == 2 {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.wizard_profile.set_lane_count(2);
                this.wizard_lane_idx = this.wizard_lane_idx.min(1);
                this.wizard_error = None;
                cx.notify();
            })),
        )
        .child(
            dark_btn(
                "wiz-lane-multi",
                format!("多路 ({} 路)", lane_count.max(3)),
                if lane_count >= 3 {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if this.wizard_profile.lanes.len() < 3 {
                    this.wizard_profile.set_lane_count(3);
                }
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
                    dark_btn("wiz-lane-minus", "-1 路", BtnStyle::Ghost).on_click(cx.listener(
                        |this, _, _, cx| {
                            let cur = this.wizard_profile.lanes.len();
                            if cur > 1 {
                                this.wizard_profile.set_lane_count(cur - 1);
                                this.wizard_lane_idx =
                                    this.wizard_lane_idx.min(cur.saturating_sub(2));
                                cx.notify();
                            }
                        },
                    )),
                )
                .child(
                    dark_btn("wiz-lane-plus", "+1 路", BtnStyle::Ghost).on_click(cx.listener(
                        |this, _, _, cx| {
                            let cur = this.wizard_profile.lanes.len();
                            if cur < 8 {
                                this.wizard_profile.set_lane_count(cur + 1);
                                cx.notify();
                            }
                        },
                    )),
                ),
        );

    let mode_scope = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            dark_btn(
                "wiz-scope-uniform",
                "全部路采用相同模式",
                if uniform {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.wizard_profile.uniform_mode = true;
                let m = this
                    .wizard_profile
                    .lanes
                    .first()
                    .map(|l| l.mode)
                    .unwrap_or(CleaningMode::Offline);
                this.wizard_profile.set_all_lanes_mode(m);
                cx.notify();
            })),
        )
        .child(
            dark_btn(
                "wiz-scope-mixed",
                "逐路独立选择离线/在线",
                if !uniform {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.wizard_profile.uniform_mode = false;
                cx.notify();
            })),
        );

    let mut lane_rows = div().flex().flex_col().gap_1p5();
    for (idx, lane) in profile.lanes.iter().enumerate() {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded_md()
            .bg(rgb(0x111214))
            .border_1()
            .border_color(rgb(0x22252b))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x9ea4b0))
                            .child(format!("第 {} 路", idx + 1)),
                    )
                    .child(render_wiz_input(
                        app,
                        ("wiz-lane-name", idx),
                        "如 A 路",
                        EditField::WizLaneName(idx),
                        92.0,
                        cx,
                    ))
                    .child(div().text_xs().text_color(rgb(0x9ea4b0)).child("箱数"))
                    .child(render_wiz_input(
                        app,
                        ("wiz-ch-cnt", idx),
                        "12",
                        EditField::WizChamberCount(idx),
                        48.0,
                        cx,
                    ))
                    .child(div().text_xs().text_color(rgb(0x9ea4b0)).child("阀数"))
                    .child(render_wiz_input(
                        app,
                        ("wiz-vl-cnt", idx),
                        "13",
                        EditField::WizValveCount(idx),
                        48.0,
                        cx,
                    )),
            );

        if !uniform {
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        dark_btn(
                            ("wiz-lane-off", idx),
                            "离线清灰",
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
                            "在线清灰",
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
                    ),
            );
        } else {
            row = row.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x9ad4ce))
                    .child(lane.mode.label()),
            );
        }
        lane_rows = lane_rows.child(row);
    }

    let name_trimmed = profile.baghouse_name.trim();
    let dir_preview = if name_trimmed.is_empty() {
        "必填：用于自动归档该除尘器的点位表、配置与录制事件".to_string()
    } else {
        let dir = pulsescope_projects_root().join(sanitize_project_name(name_trimmed));
        format!("项目目录: {}", dir.display())
    };

    let mut content = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_2p5()
                .rounded_md()
                .bg(rgb(0x131519))
                .border_1()
                .border_color(if name_trimmed.is_empty() {
                    rgb(0xc84b63)
                } else {
                    rgb(0x282b32)
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe6e8ec))
                                .child("0. 除尘器完整名称 *"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(if name_trimmed.is_empty() {
                                    rgb(0xf43f5e)
                                } else {
                                    rgb(0x6e7582)
                                })
                                .child(if name_trimmed.is_empty() { "必填项" } else { "已填写" }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(render_wiz_input(
                            app,
                            "wiz-baghouse-name",
                            "例如：3号高炉出铁场除尘器",
                            EditField::WizBaghouseName,
                            300.0,
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x9ea4b0))
                                .truncate()
                                .child(dir_preview),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x9ea4b0))
                        .child("1. 并发清灰路数（单路 / 双路 / 多路）"),
                )
                .child(lane_preset),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x9ea4b0))
                        .child("2. 清灰方式（完全由人工确认，不依赖通用点表猜测）"),
                )
                .child(if single_lane { div().into_any_element() } else { mode_scope.into_any_element() }),
        );

    if uniform {
        content = content.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    dark_btn(
                        "wiz-all-offline",
                        "离线清灰（先关提升阀再喷吹）",
                        if all_mode == CleaningMode::Offline {
                            BtnStyle::Success
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wizard_profile.set_all_lanes_mode(CleaningMode::Offline);
                        cx.notify();
                    })),
                )
                .child(
                    dark_btn(
                        "wiz-all-online",
                        "在线清灰（无提升阀，按箱体号/阀位喷吹）",
                        if all_mode == CleaningMode::Online {
                            BtnStyle::Success
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wizard_profile.set_all_lanes_mode(CleaningMode::Online);
                        cx.notify();
                    })),
                ),
        );
    }

    content.child(
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(rgb(0x9ea4b0))
                    .child("3. 各路名称与箱数 / 阀数"),
            )
            .child(lane_rows),
    )
}

fn render_step2_signal_types(app: &PulseScopeApp, cx: &mut Context<PulseScopeApp>) -> Div {
    let profile = &app.wizard_profile;
    let lane_idx = app
        .wizard_lane_idx
        .min(profile.lanes.len().saturating_sub(1));

    let mut lane_tabs = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1p5();
    for (idx, lane) in profile.lanes.iter().enumerate() {
        let tag = match lane.mode {
            CleaningMode::Offline => "离线",
            CleaningMode::Online => "在线",
        };
        lane_tabs = lane_tabs.child(
            dark_btn(
                ("wiz-tab", idx),
                format!("{} ({})", lane.name, tag),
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

    let mut content = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(lane_tabs);

    if let Some(lane) = profile.lanes.get(lane_idx) {
        content = content.child(render_lane_type_card(lane, lane_idx, cx));
    }

    content.child(
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(0x131519))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .text_xs()
            .text_color(rgb(0x9ea4b0))
            .child("此处只固定信号类型，无需导入通用表，也不用在此填写寄存器号。点击「完成定型，去填寄存器号」后将在右侧「点表」中直接手写寄存器号并另存为标准配置。"),
    )
}

fn render_lane_type_card(
    lane: &WizardLaneConfig,
    lane_idx: usize,
    cx: &mut Context<PulseScopeApp>,
) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .gap_2p5()
        .p_3()
        .rounded_md()
        .bg(rgb(0x181a1e))
        .border_1()
        .border_color(rgb(0x22252b))
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(rgb(0x9ad4ce))
                .child(format!(
                    "{} · {} · {} 箱 × {} 阀",
                    lane.name,
                    lane.mode.label(),
                    lane.chamber_count,
                    lane.valve_count
                )),
        );

    match lane.mode {
        CleaningMode::Offline => {
            card = card
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(0x111214))
                        .border_1()
                        .border_color(rgb(0x22252b))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe6e8ec))
                                .child("提升阀动作信号（Bool）"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    dark_btn(
                                        ("wiz-act-s", lane_idx),
                                        "单线圈 Bool",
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
                                        ("wiz-act-d", lane_idx),
                                        "双线圈（得电 + 失电）",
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
                                        ("wiz-pol-1", lane_idx),
                                        "得电=关(离线)",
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
                                        ("wiz-pol-2", lane_idx),
                                        "得电=开(过滤)",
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
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(0x111214))
                        .border_1()
                        .border_color(rgb(0x22252b))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe6e8ec))
                                .child("提升阀状态限位（可选 · 用于动作≠限位告警）"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    dark_btn(
                                        ("wiz-st-0", lane_idx),
                                        "无限位反馈",
                                        if lane.poppet_status_kind == PoppetStatusKind::None {
                                            BtnStyle::Primary
                                        } else {
                                            BtnStyle::Normal
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_status_kind = PoppetStatusKind::None;
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn(
                                        ("wiz-st-1", lane_idx),
                                        "单关到位限位",
                                        if lane.poppet_status_kind
                                            == PoppetStatusKind::SingleCloseLimit
                                        {
                                            BtnStyle::Primary
                                        } else {
                                            BtnStyle::Normal
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_status_kind =
                                                PoppetStatusKind::SingleCloseLimit;
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn(
                                        ("wiz-st-2", lane_idx),
                                        "双限位（开到位 + 关到位）",
                                        if lane.poppet_status_kind == PoppetStatusKind::DualLimit {
                                            BtnStyle::Primary
                                        } else {
                                            BtnStyle::Normal
                                        },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx)
                                        {
                                            l.poppet_status_kind = PoppetStatusKind::DualLimit;
                                        }
                                        cx.notify();
                                    })),
                                ),
                        ),
                );
        }
        CleaningMode::Online => {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(0x111214))
                    .border_1()
                    .border_color(rgb(0x22252b))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0xe6e8ec))
                            .child("在线箱体号信号"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                dark_btn(
                                    ("wiz-ch-int", lane_idx),
                                    "箱体号 Int",
                                    if lane.chamber_kind == ChamberSignalKind::IntIndex {
                                        BtnStyle::Primary
                                    } else {
                                        BtnStyle::Normal
                                    },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                        if l.chamber_kind != ChamberSignalKind::IntIndex {
                                            l.chamber_addr.clear();
                                            l.chamber_overrides.clear();
                                        }
                                        l.chamber_kind = ChamberSignalKind::IntIndex;
                                        l.sanitize_addrs();
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                dark_btn(
                                    ("wiz-ch-bit", lane_idx),
                                    "箱体号 Bool 位图",
                                    if lane.chamber_kind == ChamberSignalKind::Bitmap {
                                        BtnStyle::Primary
                                    } else {
                                        BtnStyle::Normal
                                    },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                        if l.chamber_kind != ChamberSignalKind::Bitmap {
                                            l.chamber_addr.clear();
                                        }
                                        l.chamber_kind = ChamberSignalKind::Bitmap;
                                        l.sanitize_addrs();
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                dark_btn(
                                    ("wiz-ch-none", lane_idx),
                                    "无箱体号（需配独立阀位 Bool）",
                                    if lane.chamber_kind == ChamberSignalKind::None {
                                        BtnStyle::Primary
                                    } else {
                                        BtnStyle::Normal
                                    },
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                        l.chamber_kind = ChamberSignalKind::None;
                                        l.pulse_kind = PulseSignalKind::MatrixBitmap;
                                    }
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }
    }

    card.child(
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2()
            .rounded_md()
            .bg(rgb(0x111214))
            .border_1()
            .border_color(rgb(0x22252b))
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(rgb(0xe6e8ec))
                    .child("脉冲阀信号类型"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        dark_btn(
                            ("wiz-p-shared", lane_idx),
                            "共用阀号 Bool（常用）",
                            if lane.pulse_kind == PulseSignalKind::SharedBitmap {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                if l.pulse_kind == PulseSignalKind::IntIndex {
                                    l.pulse_addr.clear();
                                }
                                l.pulse_kind = PulseSignalKind::SharedBitmap;
                                l.sanitize_addrs();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn(
                            ("wiz-p-int", lane_idx),
                            "脉冲阀号 Int",
                            if lane.pulse_kind == PulseSignalKind::IntIndex {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                if l.pulse_kind != PulseSignalKind::IntIndex {
                                    l.pulse_addr.clear();
                                    l.pulse_overrides.clear();
                                }
                                l.pulse_kind = PulseSignalKind::IntIndex;
                                l.sanitize_addrs();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn(
                            ("wiz-p-mat", lane_idx),
                            "独立阀位 Bool（N×M）",
                            if lane.pulse_kind == PulseSignalKind::MatrixBitmap {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(l) = this.wizard_profile.lanes.get_mut(lane_idx) {
                                if l.pulse_kind == PulseSignalKind::IntIndex {
                                    l.pulse_addr.clear();
                                }
                                l.pulse_kind = PulseSignalKind::MatrixBitmap;
                                l.sanitize_addrs();
                            }
                            cx.notify();
                        })),
                    ),
            ),
    )
}

/// 2 步纯结构定型向导浮层：定型后直接关闭并打开右侧「点表」抽屉供手写寄存器号。
pub fn render_wizard_modal(
    app: &PulseScopeApp,
    _active_frame: Option<&DecodedFrame>,
    cx: &mut Context<PulseScopeApp>,
) -> AnyElement {
    let step = app.wizard_step.min(1);
    let step_titles = ["① 路数与规模", "② 信号类型定型"];

    let step_tabs = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .children(step_titles.into_iter().enumerate().map(|(idx, title)| {
            dark_btn(
                ("wiz-step-tab", idx),
                title,
                if idx == step {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Ghost
                },
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if idx > 0 {
                    if let Err(err) = this.wizard_profile.validate_baghouse_name() {
                        this.wizard_error = Some(err.to_string());
                        this.editing_field = Some(EditField::WizBaghouseName);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                        return;
                    }
                }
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
        .max_h(px(520.0))
        .p_4()
        .gap_3()
        .overflow_y_scroll();

    scroll_body = match step {
        0 => scroll_body.child(render_step1(app, cx)),
        _ => scroll_body.child(render_step2_signal_types(app, cx)),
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
    if step == 0 {
        right_actions = right_actions.child(
            dark_btn("wiz-next", "下一步", BtnStyle::Primary).on_click(cx.listener(
                |this, _, window, cx| {
                    if let Err(err) = this.wizard_profile.validate_baghouse_name() {
                        this.wizard_error = Some(err.to_string());
                        this.editing_field = Some(EditField::WizBaghouseName);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                        return;
                    }
                    this.wizard_step = 1;
                    this.editing_field = None;
                    this.wizard_error = None;
                    cx.notify();
                },
            )),
        );
    } else {
        right_actions = right_actions.child(
            dark_btn("wiz-finish-struct", "完成定型，去填寄存器号", BtnStyle::Success)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.finish_wizard_structure(cx);
                })),
        );
    }

    div()
        .id("wizard-modal-mask")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x090a0ccc))
        .child(
            div()
                .flex()
                .flex_col()
                .w(px(720.0))
                .max_w(px(780.0))
                .rounded_lg()
                .bg(rgb(0x181a1e))
                .border_1()
                .border_color(rgb(0x333740))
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
                        .bg(rgb(0x181a1e))
                        .border_b_1()
                        .border_color(rgb(0x22252b))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .child(div().text_sm().font_semibold().child("除尘器架构定型引导"))
                                .child(step_tabs),
                        )
                        .child(
                            dark_btn("wiz-close-x", "关闭", BtnStyle::Ghost).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.close_wizard(cx);
                                }),
                            ),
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
                        .bg(rgb(0x181a1e))
                        .border_t_1()
                        .border_color(rgb(0x22252b))
                        .child(
                            dark_btn("wiz-load-json", "直接载入标准配置 (.json)", BtnStyle::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.load_wizard_json(cx);
                                    this.show_wizard_modal = false;
                                    this.show_drawer = true;
                                    this.right_tab = crate::ui::RightTab::PointTable;
                                    this.sync_wizard_probe(cx);
                                    cx.notify();
                                })),
                        )
                        .child(right_actions),
                ),
        )
        .into_any_element()
}
