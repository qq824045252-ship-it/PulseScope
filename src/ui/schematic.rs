use std::collections::BTreeMap;

use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::history::{TimingStats, fmt_duration_ms};
use crate::model::{BitBinding, BmsPointTable, DecodedFrame, PoppetState};
use crate::ui::{BtnStyle, PulseScopeApp, dark_btn};

fn read_opt_bit(
    map: &BTreeMap<u16, BitBinding>,
    ch: u16,
    frame: &DecodedFrame,
) -> Option<bool> {
    map.get(&ch).map(|b| {
        let w = frame.registers.get(&b.addr).copied().unwrap_or(0);
        let raw = ((w >> b.bit) & 1) == 1;
        if b.polarity_high { raw } else { !raw }
    })
}

/// 统计一对提升阀信号（线圈对 或 限位对）的常驻计数：(active_cnt, rest_cnt, trans_cnt, conf_cnt, max_ch)
fn count_poppet_pair(
    active_map: &BTreeMap<u16, BitBinding>,
    rest_map: &BTreeMap<u16, BitBinding>,
    frame: &DecodedFrame,
) -> Option<(u16, u16, u16, u16, u16)> {
    if active_map.is_empty() && rest_map.is_empty() {
        return None;
    }
    let mut max_ch = 0u16;
    if let Some(&k) = active_map.keys().max() {
        max_ch = max_ch.max(k);
    }
    if let Some(&k) = rest_map.keys().max() {
        max_ch = max_ch.max(k);
    }
    if max_ch == 0 {
        return None;
    }
    let mut active_cnt = 0u16;
    let mut rest_cnt = 0u16;
    let mut trans_cnt = 0u16;
    let mut conf_cnt = 0u16;
    for ch in 1..=max_ch {
        let a = read_opt_bit(active_map, ch, frame);
        let r = read_opt_bit(rest_map, ch, frame);
        match (a, r) {
            (Some(true), Some(true)) => conf_cnt += 1,
            (Some(true), Some(false)) | (Some(true), None) => active_cnt += 1,
            (Some(false), Some(true)) | (None, Some(true)) => rest_cnt += 1,
            (Some(false), Some(false)) => trans_cnt += 1,
            (Some(false), None) => rest_cnt += 1,
            (None, Some(false)) => active_cnt += 1,
            (None, None) => {}
        }
    }
    Some((active_cnt, rest_cnt, trans_cnt, conf_cnt, max_ch))
}

/// 按点表实际配置的信号独立生成提升阀常驻摘要（绝不把得电/失电改名叫开/关到位，双信号并存时并排展示）
fn summarize_global_poppets(table: &BmsPointTable, frame: &DecodedFrame) -> Vec<(String, bool)> {
    let mut pills = Vec::new();
    // 未勾选提升阀分组时，不得在顶部摘要中出现任何提升阀信息
    if !table.enabled_groups.contains("poppet") {
        return pills;
    }
    let empty = BTreeMap::new();
    let coil_on = if table.enabled_signals.contains("poppet_on") {
        &table.poppet_coil_on
    } else {
        &empty
    };
    let coil_off = if table.enabled_signals.contains("poppet_off") {
        &table.poppet_coil_off
    } else {
        &empty
    };

    if let Some((on_c, off_c, trans_c, conf_c, max_ch)) =
        count_poppet_pair(coil_on, coil_off, frame)
    {
        if frame.is_preview {
            pills.push((format!("提升阀线圈({}箱): 待机", max_ch), false));
        } else {
            let mut s = format!("线圈: 得电 {} · 失电 {}", on_c, off_c);
            if trans_c > 0 {
                s.push_str(&format!(" · 00 {}", trans_c));
            }
            if conf_c > 0 {
                s.push_str(&format!(" · 冲突 {}", conf_c));
            }
            pills.push((s, conf_c > 0));
        }
    }

    if let Some((close_c, open_c, trans_c, conf_c, max_ch)) =
        count_poppet_pair(&table.poppet_limit_close, &table.poppet_limit_open, frame)
    {
        if frame.is_preview {
            pills.push((format!("提升阀限位({}箱): 待机", max_ch), false));
        } else {
            let mut s = format!("限位: 开到位 {} · 关到位 {}", open_c, close_c);
            if trans_c > 0 {
                s.push_str(&format!(" · 过渡 {}", trans_c));
            }
            if conf_c > 0 {
                s.push_str(&format!(" · 冲突 {}", conf_c));
            }
            pills.push((s, conf_c > 0));
        }
    }

    pills
}

fn render_timing_strip(timing: &TimingStats, is_preview: bool) -> impl IntoElement {
    let (v_pulse, s_pulse) = if is_preview {
        ("--".to_string(), "连接后自动统计脉宽与间隔".to_string())
    } else {
        (
            fmt_duration_ms(timing.pulse_interval_ms),
            format!(
                "均值 {} · 脉宽 {}",
                fmt_duration_ms(timing.avg_pulse_interval_ms()),
                fmt_duration_ms(timing.last_pulse_width_ms)
            ),
        )
    };

    let (ch_badge, v_ch, s_ch) = if is_preview {
        ("待机".to_string(), "--".to_string(), "下压喷吹到抬升复位耗时".to_string())
    } else {
        let badge = timing
            .last_completed_chamber
            .map(|c| format!("箱#{}", c))
            .unwrap_or_else(|| "采集中".to_string());
        let sub = if let Some((live_ch, live_ms)) = timing.live_chamber_elapsed() {
            format!("当前箱#{} 已运行 {}", live_ch, fmt_duration_ms(Some(live_ms)))
        } else {
            format!("均值 {}", fmt_duration_ms(timing.avg_chamber_cycle_ms()))
        };
        (badge, fmt_duration_ms(timing.chamber_cycle_ms), sub)
    };

    let (lift_badge, v_lift, s_lift) = if is_preview {
        ("待机".to_string(), "--".to_string(), "相邻两箱提升阀抬升时间差".to_string())
    } else {
        let badge = if timing.poppet_lift_pair.is_empty() {
            "待测".to_string()
        } else {
            timing.poppet_lift_pair.clone()
        };
        (
            badge,
            fmt_duration_ms(timing.poppet_lift_interval_ms),
            "相邻两箱提升阀复位抬升间隔".to_string(),
        )
    };

    let (round_badge, v_round, s_round) = if is_preview {
        (
            format!("0/{}箱", timing.total_chambers),
            "--".to_string(),
            "全部箱体轮询一遍完整周期".to_string(),
        )
    } else {
        let badge = format!("{}/{}箱", timing.round_completed.len(), timing.total_chambers);
        let sub = if timing.completed_rounds > 0 {
            format!("实测完成 {} 轮", timing.completed_rounds)
        } else {
            "首轮采集中 · 实时推算".to_string()
        };
        (badge, fmt_duration_ms(timing.estimated_full_round_ms()), sub)
    };

    let stat_card = |title: &'static str,
                     badge: String,
                     val: String,
                     sub: String,
                     val_color: Rgba| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(160.0))
            .p_2()
            .rounded_md()
            .bg(rgb(0x0b1221))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_xs().text_color(rgb(0x94a3b8)).child(title))
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(0x131f36))
                            .text_xs()
                            .text_color(rgb(0xcbd5e1))
                            .child(badge),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(val_color)
                    .child(val),
            )
            .child(div().text_xs().text_color(rgb(0x64748b)).child(sub))
    };

    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .flex_shrink_0()
        .items_stretch()
        .gap_2()
        .pt_1()
        .child(stat_card(
            "脉冲阀实际喷吹间隔",
            "实测".into(),
            v_pulse,
            s_pulse,
            rgb(0x38bdf8),
        ))
        .child(stat_card(
            "单箱周期 (下压→抬升)",
            ch_badge,
            v_ch,
            s_ch,
            rgb(0xa78bfa),
        ))
        .child(stat_card(
            "提升阀抬升间隔",
            lift_badge,
            v_lift,
            s_lift,
            rgb(0x34d399),
        ))
        .child(stat_card(
            "全箱体轮询周期",
            round_badge,
            v_round,
            s_round,
            rgb(0xfbbf24),
        ))
}

/// 渲染纯瞬时状态示意图（全宽排布，完全由点表动态生成，提升阀线圈与限位独立常驻显示）
pub fn render_schematic(
    frame: Option<&DecodedFrame>,
    table: &BmsPointTable,
    timing: &TimingStats,
    status_line: &str,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let Some(frame) = frame else {
        return div()
            .id("schematic-empty")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .items_center()
            .justify_center()
            .p_6()
            .rounded_lg()
            .bg(rgb(0x111827))
            .border_1()
            .border_color(rgb(0x1f2937))
            .gap_3()
            .child(div().text_sm().font_semibold().child("第一步：导入点位表"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .child("导入任意项目 Excel 点位表后，界面会自动按实际箱数、阀数、在线/离线模式与模拟量生成视图。"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .pt_1()
                    .child(
                        dark_btn("empty-import", "导入 Excel 点表 (.xlsx)", BtnStyle::Primary)
                            .px_4()
                            .py_1p5()
                            .on_click(cx.listener(|this, _, _, cx| this.import_excel(cx))),
                    )
                    .child(
                        dark_btn("empty-export", "导出标准模板 (.xlsx)", BtnStyle::Normal)
                            .px_4()
                            .py_1p5()
                            .on_click(cx.listener(|this, _, _, cx| this.export_excel(cx))),
                    ),
            )
            .child(div().text_xs().text_color(rgb(0x64748b)).child(status_line.to_string()));
    };

    // 顶部工艺模拟量 + 提升阀常驻状态栏（线圈与限位严格独立展示）
    let mut left_vals = div().flex().flex_row().flex_wrap().items_center().gap_3().text_xs();
    if frame.is_preview {
        left_vals = left_vals.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x1e293b))
                .text_color(rgb(0x94a3b8))
                .child("结构预览 · 未连接 PLC"),
        );
    }
    if let Some(run) = frame.running {
        left_vals = left_vals.child(
            div()
                .text_color(if run { rgb(0x34d399) } else { rgb(0x94a3b8) })
                .child(if run { "除尘器: 运行中" } else { "除尘器: 停机" }),
        );
    }
    for a in &frame.analogs {
        let val_str = if frame.is_preview {
            "--".to_string()
        } else {
            a.val.to_string()
        };
        left_vals = left_vals.child(
            div()
                .text_color(if a.name.contains("压力") || a.name.contains("压差") {
                    rgb(0x34d399)
                } else {
                    rgb(0xfbbf24)
                })
                .child(format!("{}({}): {}", a.name, a.addr, val_str)),
        );
    }
    for (summary, has_conf) in summarize_global_poppets(table, frame) {
        let is_limit = summary.starts_with("限位") || summary.starts_with("提升阀限位");
        let (bg_c, bd_c, fg_c) = if has_conf {
            (rgb(0x4c0519), rgb(0xf43f5e), rgb(0xfecdd3))
        } else if is_limit {
            (rgb(0x064e3b), rgb(0x10b981), rgb(0xd1fae5))
        } else {
            (rgb(0x1e1b4b), rgb(0x6366f1), rgb(0xc7d2fe))
        };
        left_vals = left_vals.child(
            div()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(bg_c)
                .border_1()
                .border_color(bd_c)
                .text_color(fg_c)
                .child(summary),
        );
    }

    let header = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_3()
        .pb_2()
        .border_b_1()
        .border_color(rgb(0x1e293b))
        .child(left_vals)
        .child(
            div()
                .text_xs()
                .text_color(rgb(0x94a3b8))
                .child(if frame.is_preview {
                    "点击「连接」开始实时采集".to_string()
                } else {
                    format!("采样 #{} · {}", frame.tick, frame.timestamp)
                }),
        );

    let mut scroll_body = div()
        .id("schematic-scroll-body")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .gap_2p5()
        .pt_2()
        .overflow_y_scroll();

    if !frame.anomalies.is_empty() {
        scroll_body = scroll_body.child(
            div()
                .flex_shrink_0()
                .px_3()
                .py_1p5()
                .rounded_md()
                .bg(rgb(0x4c0519))
                .border_1()
                .border_color(rgb(0xf43f5e))
                .text_xs()
                .text_color(rgb(0xfecdd3))
                .child(frame.anomalies.join("  |  ")),
        );
    }

    if frame.groups.is_empty() {
        let mut empty_box = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(rgb(0x0b0f17))
            .text_xs()
            .text_color(rgb(0x94a3b8))
            .child(if table.group_options.is_empty() {
                "当前点表未包含箱体/脉冲阀点位，上方与下方将实时展示已解析的模拟量与寄存器状态。".to_string()
            } else {
                format!(
                    "点表列出了 {} 组候选点位，但尚未勾选实际使用的分组。点表只是全部点位清单，不一定都投用；请到右侧「点表」中勾选。",
                    table.group_options.len()
                )
            });
        if !table.group_options.is_empty() {
            empty_box = empty_box.child(
                dark_btn("empty-open-pt", "打开点表勾选使用分组", BtnStyle::Primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_drawer = true;
                        this.right_tab = crate::ui::RightTab::PointTable;
                        cx.notify();
                    })),
            );
        }
        scroll_body = scroll_body.child(empty_box);
    }

    for group in &frame.groups {
        let mut g_box = div().flex().flex_col().flex_shrink_0().gap_1p5();
        g_box = g_box.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(div().text_xs().font_semibold().child(group.name.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child({
                            let vc = group
                                .chambers
                                .first()
                                .map(|c| c.valves.len())
                                .unwrap_or(0);
                            if vc > 0 {
                                format!("瞬时状态 · {} 箱 × {} 阀", group.chambers.len(), vc)
                            } else {
                                format!("瞬时状态 · {} 箱", group.chambers.len())
                            }
                        }),
                ),
        );

        // 超过 12 箱：紧凑型「箱体条 + 共用脉冲阀条」
        if group.chambers.len() > 12 {
            let mut ch_strip = div().flex().flex_row().flex_wrap().items_start().gap_1();
            for ch in &group.chambers {
                ch_strip = ch_strip.child(
                    div()
                        .w(px(40.0))
                        .py_1()
                        .rounded_sm()
                        .text_center()
                        .text_xs()
                        .bg(if ch.active_online { rgb(0x0284c7) } else { rgb(0x0b0f17) })
                        .border_1()
                        .border_color(if ch.active_online { rgb(0x38bdf8) } else { rgb(0x1f2937) })
                        .text_color(if ch.active_online { rgb(0xf8fafc) } else { rgb(0x64748b) })
                        .child(format!("{}#", ch.num)),
                );
            }

            let valve_count = group.chambers.first().map(|c| c.valves.len()).unwrap_or(0);
            let mut v_strip = div().flex().flex_row().flex_wrap().items_start().gap_1();
            for v_idx in 0..valve_count {
                let v_num = (v_idx + 1) as u16;
                let firing = group.active_pulse_val == v_num && group.active_ch_num > 0;
                v_strip = v_strip.child(
                    div()
                        .w(px(44.0))
                        .py_1()
                        .rounded_sm()
                        .text_center()
                        .text_xs()
                        .bg(if firing { rgb(0x0ea5e9) } else { rgb(0x0b0f17) })
                        .border_1()
                        .border_color(if firing { rgb(0x7dd3fc) } else { rgb(0x1f2937) })
                        .text_color(if firing { rgb(0x020617) } else { rgb(0x64748b) })
                        .child(format!("V{}", v_num)),
                );
            }

            g_box = g_box.child(ch_strip);
            if valve_count > 0 {
                g_box = g_box
                    .child(div().text_xs().text_color(rgb(0x64748b)).child("共用脉冲阀:"))
                    .child(v_strip);
            }
            scroll_body = scroll_body.child(g_box);
            continue;
        }

        // 12 箱及以下：全宽紧凑箱体卡片网格（148px 宽，1920px 屏一排可放 12 箱）
        let has_coil = group.has_coil_on || group.has_coil_off;
        let has_limit = group.has_limit_open || group.has_limit_close;
        let has_cmd = group.has_cmd_down || group.has_cmd_up;

        let mut grid = div().flex().flex_row().flex_wrap().items_start().gap_1p5();
        for ch in &group.chambers {
            let border = if frame.is_preview {
                rgb(0x1f2937)
            } else {
                match ch.poppet_state {
                    PoppetState::Conflict => rgb(0xf43f5e),
                    PoppetState::Closed => rgb(0xf97316),
                    PoppetState::Transition => rgb(0xfbbf24),
                    _ if ch.active_online => rgb(0x38bdf8),
                    _ => rgb(0x1f2937),
                }
            };

            let mut card = div()
                .flex()
                .flex_col()
                .w(px(148.0))
                .p_1p5()
                .rounded_md()
                .bg(rgb(0x0b0f17))
                .border_1()
                .border_color(border)
                .gap_1();

            let active_v = ch.valves.iter().find(|v| v.firing).map(|v| v.num);
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(div().font_semibold().child(format!("{}# 箱", ch.num)))
                    .child(
                        div()
                            .text_color(if active_v.is_some() {
                                rgb(0x38bdf8)
                            } else {
                                rgb(0x475569)
                            })
                            .child(if frame.is_preview {
                                "待机".into()
                            } else {
                                active_v.map(|v| format!("V{}", v)).unwrap_or_else(|| "空闲".into())
                            }),
                    ),
            );

            if group.is_offline {
                // 1. 线圈独立行（仅当点表含得电/失电时显示）
                if has_coil {
                    let (lbl, bg_c) = if frame.is_preview {
                        ("线圈待机", rgb(0x1e293b))
                    } else {
                        match ch.coil_state {
                            PoppetState::Closed => ("得电", rgb(0x7c2d12)),
                            PoppetState::Transition => ("线圈00", rgb(0x78350f)),
                            PoppetState::Conflict => ("冲突11", rgb(0x881337)),
                            _ => ("失电", rgb(0x1e1b4b)),
                        }
                    };
                    let sub = if frame.is_preview {
                        "--".to_string()
                    } else {
                        let mut parts = Vec::new();
                        if let Some(v) = ch.coil_on {
                            parts.push(format!("得:{}", if v { 1 } else { 0 }));
                        }
                        if let Some(v) = ch.coil_off {
                            parts.push(format!("失:{}", if v { 1 } else { 0 }));
                        }
                        parts.join(" ")
                    };
                    card = card.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_1()
                            .py_0p5()
                            .rounded_sm()
                            .bg(bg_c)
                            .text_xs()
                            .child(lbl)
                            .child(sub),
                    );
                }

                // 2. 限位独立行（仅当点表含开到位/关到位/上下限时显示）
                if has_limit {
                    let (lbl, bg_c) = if frame.is_preview {
                        ("限位待机", rgb(0x1e293b))
                    } else {
                        match ch.limit_state {
                            PoppetState::Closed => ("关到位", rgb(0x7c2d12)),
                            PoppetState::Transition => ("过渡00", rgb(0x78350f)),
                            PoppetState::Conflict => ("冲突11", rgb(0x881337)),
                            _ => ("开到位", rgb(0x064e3b)),
                        }
                    };
                    let sub = if frame.is_preview {
                        "--".to_string()
                    } else {
                        let mut parts = Vec::new();
                        if let Some(v) = ch.limit_open {
                            parts.push(format!("开:{}", if v { 1 } else { 0 }));
                        }
                        if let Some(v) = ch.limit_close {
                            parts.push(format!("关:{}", if v { 1 } else { 0 }));
                        }
                        parts.join(" ")
                    };
                    card = card.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_1()
                            .py_0p5()
                            .rounded_sm()
                            .bg(bg_c)
                            .text_xs()
                            .child(lbl)
                            .child(sub),
                    );
                }

                // 3. 命令独立行（仅当点表含下压/上拉命令时显示）
                if has_cmd {
                    let sub = if frame.is_preview {
                        "命令待机".to_string()
                    } else {
                        let mut parts = Vec::new();
                        if let Some(v) = ch.cmd_down {
                            parts.push(format!("压:{}", if v { 1 } else { 0 }));
                        }
                        if let Some(v) = ch.cmd_up {
                            parts.push(format!("拉:{}", if v { 1 } else { 0 }));
                        }
                        parts.join(" ")
                    };
                    let active_cmd = ch.cmd_down == Some(true) || ch.cmd_up == Some(true);
                    card = card.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_1()
                            .py_0p5()
                            .rounded_sm()
                            .bg(if active_cmd { rgb(0x78350f) } else { rgb(0x131f36) })
                            .text_xs()
                            .text_color(if active_cmd { rgb(0xfef3c7) } else { rgb(0x94a3b8) })
                            .child("命令")
                            .child(sub),
                    );
                }
            }

            if !ch.valves.is_empty() {
                let mut valves_row = div().flex().flex_row().flex_wrap().items_start().gap_0p5();
                for vl in &ch.valves {
                    valves_row = valves_row.child(
                        div()
                            .w(px(23.0))
                            .py_0p5()
                            .rounded_sm()
                            .text_center()
                            .text_xs()
                            .bg(if vl.firing { rgb(0x0ea5e9) } else { rgb(0x1e293b) })
                            .text_color(if vl.firing { rgb(0x020617) } else { rgb(0x64748b) })
                            .child(format!("{}", vl.num)),
                    );
                }
                card = card.child(valves_row);
            }
            grid = grid.child(card);
        }

        g_box = g_box.child(grid);
        scroll_body = scroll_body.child(g_box);
    }

    if !frame.groups.is_empty() {
        scroll_body = scroll_body.child(render_timing_strip(timing, frame.is_preview));
    }

    div()
        .id("schematic-panel")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .p_3()
        .rounded_lg()
        .bg(rgb(0x111827))
        .border_1()
        .border_color(rgb(0x1f2937))
        .overflow_hidden()
        .child(header)
        .child(scroll_body)
}
