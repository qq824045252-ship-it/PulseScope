use std::collections::BTreeMap;

use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::history::{HistoryRing, TimingStats, fmt_duration_ms};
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

/// 按实际解码出的离线分组汇总提升阀线圈/限位常驻摘要（不硬编码 `poppet` 分组键，
/// 向导生成的 `lane-1` / `lane-2` 等多路离线分组同样能显示顶部汇总胶囊）。
fn summarize_global_poppets(_table: &BmsPointTable, frame: &DecodedFrame) -> Vec<(String, bool)> {
    let mut pills = Vec::new();
    let mut coil_on_c = 0u16;
    let mut coil_off_c = 0u16;
    let mut coil_trans_c = 0u16;
    let mut coil_conf_c = 0u16;
    let mut coil_max_ch = 0u16;
    let mut has_coil = false;
    let mut limit_open_c = 0u16;
    let mut limit_close_c = 0u16;
    let mut limit_trans_c = 0u16;
    let mut limit_conf_c = 0u16;
    let mut limit_max_ch = 0u16;
    let mut has_limit = false;

    for g in &frame.groups {
        if !g.is_offline {
            continue;
        }
        if g.has_coil_on || g.has_coil_off {
            has_coil = true;
            coil_max_ch += g.chambers.len() as u16;
            for ch in &g.chambers {
                match ch.coil_state {
                    PoppetState::Closed => coil_on_c += 1,
                    PoppetState::Open => coil_off_c += 1,
                    PoppetState::Transition => coil_trans_c += 1,
                    PoppetState::Conflict => coil_conf_c += 1,
                    PoppetState::None => {}
                }
            }
        }
        if g.has_limit_open || g.has_limit_close {
            has_limit = true;
            limit_max_ch += g.chambers.len() as u16;
            for ch in &g.chambers {
                match ch.limit_state {
                    PoppetState::Closed => limit_close_c += 1,
                    PoppetState::Open => limit_open_c += 1,
                    PoppetState::Transition => limit_trans_c += 1,
                    PoppetState::Conflict => limit_conf_c += 1,
                    PoppetState::None => {}
                }
            }
        }
    }

    if has_coil {
        if frame.is_preview {
            pills.push((format!("提升阀线圈({}箱): 待机", coil_max_ch), false));
        } else {
            let mut s = format!("线圈: 得电 {} · 失电 {}", coil_on_c, coil_off_c);
            if coil_trans_c > 0 {
                s.push_str(&format!(" · 00 {}", coil_trans_c));
            }
            if coil_conf_c > 0 {
                s.push_str(&format!(" · 冲突 {}", coil_conf_c));
            }
            pills.push((s, coil_conf_c > 0));
        }
    }

    if has_limit {
        if frame.is_preview {
            pills.push((format!("提升阀限位({}箱): 待机", limit_max_ch), false));
        } else {
            let mut s = format!("限位: 开到位 {} · 关到位 {}", limit_open_c, limit_close_c);
            if limit_trans_c > 0 {
                s.push_str(&format!(" · 过渡 {}", limit_trans_c));
            }
            if limit_conf_c > 0 {
                s.push_str(&format!(" · 冲突 {}", limit_conf_c));
            }
            pills.push((s, limit_conf_c > 0));
        }
    }

    pills
}

fn render_timing_strip(
    timing: &TimingStats,
    is_preview: bool,
    has_offline: bool,
    total_chambers_fallback: usize,
    now_ms: u64,
) -> impl IntoElement {
    let total_ch = if timing.total_chambers > 0 {
        timing.total_chambers
    } else {
        total_chambers_fallback
    };

    let (v_width, s_width) = if is_preview {
        ("--".to_string(), "单阀得电喷吹持续宽度".to_string())
    } else {
        (
            fmt_duration_ms(timing.last_pulse_width_ms),
            format!("均值 {}", fmt_duration_ms(timing.avg_pulse_width_ms())),
        )
    };

    let (v_pulse, s_pulse) = if is_preview {
        ("--".to_string(), "相邻两阀喷吹上升沿间隔".to_string())
    } else {
        (
            fmt_duration_ms(timing.pulse_interval_ms),
            format!("均值 {}", fmt_duration_ms(timing.avg_pulse_interval_ms())),
        )
    };

    let (v_offline_delay, s_offline_delay) = if is_preview {
        ("-- / --".to_string(), "关阀→首喷 / 末喷→抬升沉降".to_string())
    } else {
        (
            format!(
                "{} / {}",
                fmt_duration_ms(timing.pre_pulse_delay_ms),
                fmt_duration_ms(timing.post_pulse_settle_ms)
            ),
            "关阀首喷延时 / 末喷沉降时间".to_string(),
        )
    };

    let (ch_badge, v_ch, s_ch) = if is_preview {
        (
            "待机".to_string(),
            "--".to_string(),
            if has_offline {
                "下压喷吹到抬升复位耗时".to_string()
            } else {
                "单箱脉冲喷吹完成耗时".to_string()
            },
        )
    } else {
        let badge = timing
            .last_completed_chamber
            .map(|c| format!("箱#{}", c))
            .unwrap_or_else(|| "采集中".to_string());
        let sub = if let Some((live_ch, live_ms)) = timing.live_chamber_elapsed(now_ms) {
            format!("当前箱#{} 已运行 {}", live_ch, fmt_duration_ms(Some(live_ms)))
        } else {
            format!("均值 {}", fmt_duration_ms(timing.avg_chamber_cycle_ms()))
        };
        (badge, fmt_duration_ms(timing.chamber_cycle_ms), sub)
    };

    let (lift_badge, v_lift, s_lift) = if is_preview {
        (
            "待机".to_string(),
            "--".to_string(),
            if has_offline {
                "相邻两箱提升阀抬升时间差".to_string()
            } else {
                "相邻两箱清灰切换时间差".to_string()
            },
        )
    } else {
        let badge = if timing.poppet_lift_pair.is_empty() {
            "待测".to_string()
        } else {
            timing.poppet_lift_pair.clone()
        };
        (
            badge,
            fmt_duration_ms(timing.poppet_lift_interval_ms),
            if has_offline {
                "相邻两箱提升阀复位抬升间隔".to_string()
            } else {
                "相邻两箱在线清灰切换间隔".to_string()
            },
        )
    };

    let (round_badge, v_round, s_round) = if is_preview {
        (
            format!("0/{}箱", total_ch),
            "--".to_string(),
            "全部箱体轮询一遍完整周期".to_string(),
        )
    } else {
        let badge = format!("{}/{}箱", timing.round_completed.len(), total_ch);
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
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .px_2()
            .py_1p5()
            .rounded_md()
            .bg(rgb(0x131519))
            .border_1()
            .border_color(rgb(0x282b32))
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(div().text_xs().text_color(rgb(0x9ea4b0)).truncate().child(title))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(0x20232a))
                            .text_xs()
                            .text_color(rgb(0xd0d4dc))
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
            .child(div().text_xs().text_color(rgb(0x6e7582)).truncate().child(sub))
    };

    let mut strip = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .h(px(78.0))
        .overflow_hidden()
        .items_stretch()
        .gap_2()
        .child(stat_card(
            "脉冲阀喷吹脉宽",
            "实测".into(),
            v_width,
            s_width,
            rgb(0x79c0b8),
        ))
        .child(stat_card(
            "脉冲阀喷吹间隔",
            "实测".into(),
            v_pulse,
            s_pulse,
            rgb(0x9ad4ce),
        ));
    if has_offline {
        strip = strip.child(stat_card(
            "关阀首喷 / 沉降",
            "离线延时".into(),
            v_offline_delay,
            s_offline_delay,
            rgb(0xf5d08a),
        ));
    }
    strip
        .child(stat_card(
            if has_offline {
                "单箱周期 (下压→抬升)"
            } else {
                "单箱清灰周期"
            },
            ch_badge,
            v_ch,
            s_ch,
            rgb(0xc4b5fd),
        ))
        .child(stat_card(
            if has_offline {
                "提升阀抬升间隔"
            } else {
                "箱间切换间隔"
            },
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

/// 点表已加载后引导卡片顶部的图标（列表勾选）
const ICON_ONBOARD_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m3 17 2 2 4-4"/><path d="m3 7 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/></svg>"##;


/// 尚未应用任何点表（未导入 Excel、也未完成配置引导）时的引导页：
/// 第一步先连接设备，连接成功后再导入通用点表或在配置引导中编辑并另存为 .xlsx/.json。
pub fn render_empty_schematic(
    status_line: &str,
    connected: bool,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let (title, badge, desc) = if connected {
        (
            "第二步：导入通用点表或启动配置引导",
            "已连接设备",
            "设备已连接。可启动「配置引导」定型信号类型后，在右侧「点表」直接手写寄存器号并另存为标准配置；也可直接导入通用 Excel 点表。",
        )
    } else {
        (
            "第一步：连接设备",
            "连接后可导入通用点表或手动引导配置",
            "不需要先导入点表也能连接。连接后通过「配置引导」定型，再在右侧「点表」手写寄存器号并另存为标准配置，或直接导入通用表。",
        )
    };

    let mut buttons = div().flex().flex_row().flex_wrap().justify_center().gap_2().pt_1();
    if !connected {
        buttons = buttons.child(
            dark_btn("empty-connect", "连接设备", BtnStyle::Success)
                .px_4()
                .py_1p5()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_conn_modal = true;
                    cx.notify();
                })),
        );
    }
    buttons = buttons
        .child(
            dark_btn("empty-wizard", "启动配置引导", BtnStyle::Primary)
                .px_4()
                .py_1p5()
                .on_click(cx.listener(|this, _, _, cx| this.open_wizard(cx))),
        )
        .child(
            dark_btn("empty-import", "导入通用点表 (.xlsx)", BtnStyle::Normal)
                .px_4()
                .py_1p5()
                .on_click(cx.listener(|this, _, _, cx| this.import_excel(cx))),
        )
        .child(
            dark_btn("empty-export", "导出标准模板 (.xlsx)", BtnStyle::Ghost)
                .px_4()
                .py_1p5()
                .on_click(cx.listener(|this, _, _, cx| this.export_excel(cx))),
        );

    div()
        .id("schematic-empty")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .p_6()
        .rounded_lg()
        .bg(rgb(0x181a1e))
        .border_1()
        .border_color(rgb(0x282b32))
        .gap_3()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().text_sm().font_semibold().child(title))
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x22252b))
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .child(badge),
                ),
        )
        .child(div().text_xs().text_color(rgb(0x9ea4b0)).child(desc))
        .child(buttons)
        .child(div().text_xs().text_color(rgb(0x6e7582)).child(status_line.to_string()))
}

/// 引导跳转到诊断抽屉「点表」页（关闭/启用分组、查看解析明细）
fn open_point_table_drawer(
    cx: &mut Context<PulseScopeApp>,
) -> impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static {
    cx.listener(|this, _, _, cx| {
        this.show_drawer = true;
        this.right_tab = crate::ui::RightTab::PointTable;
        this.editing_field = None;
        cx.notify();
    })
}

/// 点表已加载后的紧凑引导条：默认全部启用，引导用户到诊断抽屉关闭不用的分组。
/// 不提供启用候选卡片——分组默认启用，若要关闭请到诊断抽屉「点表」。
fn render_point_table_guide(
    table: &BmsPointTable,
    connected: bool,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let has_groups = !table.group_options.is_empty();
    let any_enabled = has_groups && !table.views.first().map(|v| v.groups.is_empty()).unwrap_or(true);
    let title = if !has_groups {
        "点表已加载 · 仅包含模拟量或寄存器点位"
    } else if any_enabled {
        "点表已加载，全部分组默认已启用"
    } else {
        "所有分组均已关闭"
    };
    let analog_names = if table.analogs.is_empty() {
        String::new()
    } else {
        let mut names: Vec<String> = table
            .analogs
            .iter()
            .take(6)
            .map(|a| format!("{}({})", a.name, a.addr))
            .collect();
        if table.analogs.len() > 6 {
            names.push(format!("等 {} 个", table.analogs.len()));
        }
        format!("（{}）", names.join("、"))
    };
    let desc = if !has_groups {
        format!(
            "当前点表「{}」解析出 {} 个有效点位、模拟量 {} 个{}，但未识别到箱体 / 脉冲阀分组。可点击「启动配置引导」在当前点表基础上补充编辑并另存为 .xlsx。",
            table.source_name,
            table.effective_rows.len(),
            table.analogs.len(),
            analog_names
        )
    } else {
        format!(
            "当前点表「{}」解析出 {} 个有效点位、模拟量 {} 个{}。在右上「诊断抽屉 → 点表」中重新勾选需要监控的分组，界面会立即恢复显示。",
            table.source_name,
            table.effective_rows.len(),
            table.analogs.len(),
            analog_names
        )
    };

    let mut actions = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_center()
        .items_center()
        .gap_2();
    if !connected {
        actions = actions.child(
            dark_btn("onb-connect", "配置并连接设备", BtnStyle::Success)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_conn_modal = true;
                    cx.notify();
                })),
        );
    }
    actions = actions
        .child(
            dark_btn("onb-wizard", "启动配置引导", BtnStyle::Primary)
                .on_click(cx.listener(|this, _, _, cx| this.open_wizard(cx))),
        )
        .child(
            dark_btn(
                "onb-open-pt",
                if any_enabled {
                    "打开诊断抽屉关闭不用的分组"
                } else {
                    "打开诊断抽屉"
                },
                BtnStyle::Primary,
            )
            .on_click(open_point_table_drawer(cx)),
        )
        .child(
            dark_btn("onb-import", "导入其他点表", BtnStyle::Ghost)
                .on_click(cx.listener(|this, _, _, cx| this.import_excel(cx))),
        );

    div()
        .id("schematic-onboarding")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .items_center()
        .justify_center()
        .gap_3()
        .py_6()
        .px_4()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(54.0))
                        .h(px(54.0))
                        .rounded_full()
                        .bg(rgb(0x0c4a6e))
                        .border_1()
                        .border_color(rgb(0x79c0b8))
                        .child(
                            svg()
                                .data(ICON_ONBOARD_SVG)
                                .size(px(24.0))
                                .text_color(rgb(0x9ad4ce)),
                        ),
                )
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .text_color(rgb(0xf3f4f6))
                        .child(title),
                )
                .child(
                    div()
                        .max_w(px(620.0))
                        .text_center()
                        .text_xs()
                        .text_color(rgb(0x9ea4b0))
                        .child(desc),
                ),
        )
        .child(actions)
}

/// 点表加载后的顶部引导条：全部分组默认已启用，引导到诊断抽屉关闭不用的分组。
fn render_default_enabled_banner(
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    div()
        .id("schematic-enabled-banner")
        .flex()
        .flex_row()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .rounded_md()
        .bg(rgb(0x131519))
        .border_1()
        .border_color(rgb(0x1e2d4a))
        .text_xs()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(rgb(0x064e3b))
                        .border_1()
                        .border_color(rgb(0x10b981))
                        .text_color(rgb(0xd1fae5))
                        .child("全部已启用"),
                )
                .child(
                    div()
                        .text_color(rgb(0xd0d4dc))
                        .child("点表加载后全部分组默认已启用，现场不用的分组请到「诊断抽屉 → 点表」中关闭。"),
                ),
        )
        .child(
            dark_btn("banner-open-pt", "去关闭不用的分组", BtnStyle::Primary)
                .on_click(open_point_table_drawer(cx)),
        )
}

/// 渲染纯瞬时状态示意图（全宽排布，完全由点表动态生成，提升阀线圈与限位独立常驻显示）
pub fn render_schematic(
    frame: Option<&DecodedFrame>,
    table: &BmsPointTable,
    history: &HistoryRing,
    status_line: &str,
    connected: bool,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<PulseScopeApp>,
) -> AnyElement {
    let timing = &history.timing;
    let Some(frame) = frame else {
        return render_empty_schematic(status_line, connected, cx).into_any_element();
    };

    // 顶部工艺模拟量 + 提升阀常驻状态栏（强制单行防换行抖动，线圈与限位严格独立展示）
    let mut left_vals = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .items_center()
        .gap_3()
        .text_xs();
    if frame.is_preview {
        left_vals = left_vals.child(
            div()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x22252b))
                .text_color(rgb(0x9ea4b0))
                .child("结构预览 · 未连接 PLC"),
        );
    }
    if let Some(run) = frame.running {
        left_vals = left_vals.child(
            div()
                .text_color(if run { rgb(0x34d399) } else { rgb(0x9ea4b0) })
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
            (rgb(0x262118), rgb(0xd99b38), rgb(0xf5d08a))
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

    if !frame.anomalies.is_empty() {
        let anomaly_text = frame.anomalies.join(" | ");
        left_vals = left_vals.child(
            div()
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(rgb(0x4c0519))
                .border_1()
                .border_color(rgb(0xf43f5e))
                .text_color(rgb(0xfecdd3))
                .truncate()
                .child(anomaly_text),
        );
    }

    // 固定单行高度防止模拟量数值位数跳变或异常告警闪现导致上区高度抖动
    let header = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .h(px(34.0))
        .items_center()
        .justify_between()
        .gap_3()
        .pb_1p5()
        .border_b_1()
        .border_color(rgb(0x22252b))
        .overflow_hidden()
        .child(left_vals)
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_xs()
                .text_color(rgb(0x9ea4b0))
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
        .overflow_y_scroll()
        .track_scroll(scroll_handle);

    if !table.group_options.is_empty()
        && table.enabled_groups.len() >= table.group_options.len()
        && table.views.first().map(|v| !v.groups.is_empty()).unwrap_or(false)
        && table.views.first().map(|v| v.id != "wizard").unwrap_or(true)
    {
        scroll_body = scroll_body.child(render_default_enabled_banner(cx));
    }

    // 异常告警已收敛至顶部固定单行 header，避免动态插拔告警条引起箱体网格上下跳动

    if frame.groups.is_empty() {
        scroll_body = scroll_body.child(render_point_table_guide(table, connected, cx));
    }

    let multi_group = frame.groups.len() > 1;
    for (gi, group) in frame.groups.iter().enumerate() {
        let mut g_box = div().flex().flex_col().flex_shrink_0().gap_1p5();
        let group_timing_badge = if multi_group && !frame.is_preview {
            history.timing_for_group(gi).map(|gt| {
                let pw = fmt_duration_ms(gt.last_pulse_width_ms);
                let pi = fmt_duration_ms(gt.pulse_interval_ms);
                let cc = fmt_duration_ms(gt.chamber_cycle_ms);
                format!("本路时序 · 脉宽 {} · 间隔 {} · 箱周期 {}", pw, pi, cc)
            })
        } else {
            None
        };
        g_box = g_box.child(
            div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .h(px(22.0))
                .overflow_hidden()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_semibold()
                                .child(group.name.clone()),
                        )
                        .children(group_timing_badge.map(|badge| {
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(0x131519))
                                .border_1()
                                .border_color(rgb(0x282b32))
                                .text_xs()
                                .text_color(rgb(0x9ad4ce))
                                .truncate()
                                .child(badge)
                        })),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(rgb(0x6e7582))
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
                        .bg(if ch.active_online { rgb(0x323741) } else { rgb(0x111214) })
                        .border_1()
                        .border_color(if ch.active_online { rgb(0x79c0b8) } else { rgb(0x282b32) })
                        .text_color(if ch.active_online { rgb(0xf3f4f6) } else { rgb(0x6e7582) })
                        .child(format!("{}#", ch.num)),
                );
            }

            let valve_count = group.chambers.first().map(|c| c.valves.len()).unwrap_or(0);
            let mut v_strip = div().flex().flex_row().flex_wrap().items_start().gap_1();
            for v_idx in 0..valve_count {
                let v_num = (v_idx + 1) as u16;
                let firing = group.active_pulse_vals.contains(&v_num);
                v_strip = v_strip.child(
                    div()
                        .w(px(44.0))
                        .py_1()
                        .rounded_sm()
                        .text_center()
                        .text_xs()
                        .bg(if firing { rgb(0x79c0b8) } else { rgb(0x111214) })
                        .border_1()
                        .border_color(if firing { rgb(0x9ad4ce) } else { rgb(0x282b32) })
                        .text_color(if firing { rgb(0x111214) } else { rgb(0x6e7582) })
                        .child(format!("V{}", v_num)),
                );
            }

            g_box = g_box.child(ch_strip);
            if valve_count > 0 {
                g_box = g_box
                    .child(div().text_xs().text_color(rgb(0x6e7582)).child("共用脉冲阀:"))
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
                rgb(0x282b32)
            } else if ch.action_limit_mismatch {
                // 动作与限位稳态不一致：优先用醒目告警色标出箱体卡片
                rgb(0xf43f5e)
            } else {
                match ch.poppet_state {
                    PoppetState::Conflict => rgb(0xf43f5e),
                    PoppetState::Closed => rgb(0xf97316),
                    PoppetState::Transition => rgb(0xfbbf24),
                    _ if ch.active_online => rgb(0x79c0b8),
                    _ => rgb(0x282b32),
                }
            };

            let mut card = div()
                .flex()
                .flex_col()
                .w(px(148.0))
                .p_1p5()
                .rounded_md()
                .bg(rgb(0x111214))
                .border_1()
                .border_color(border)
                .gap_1();

            let active_v = ch.valves.iter().find(|v| v.firing).map(|v| v.num);
            let show_mismatch = !frame.is_preview && ch.action_limit_mismatch;
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .h(px(18.0))
                    .overflow_hidden()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(div().font_semibold().whitespace_nowrap().child(format!("{}# 箱", ch.num)))
                    .child(if show_mismatch {
                        div()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(0x881337))
                            .text_color(rgb(0xfecdd3))
                            .whitespace_nowrap()
                            .child("动作≠限位")
                            .into_any_element()
                    } else {
                        div()
                            .whitespace_nowrap()
                            .text_color(if active_v.is_some() {
                                rgb(0x79c0b8)
                            } else {
                                rgb(0x464c58)
                            })
                            .child(if frame.is_preview {
                                "待机".into()
                            } else {
                                active_v.map(|v| format!("V{}", v)).unwrap_or_else(|| "空闲".into())
                            })
                            .into_any_element()
                    }),
            );

            if group.is_offline {
                // 1. 线圈独立行（仅当点表含得电/失电时显示）
                if has_coil {
                    let (lbl, bg_c) = if frame.is_preview {
                        ("线圈待机", rgb(0x22252b))
                    } else {
                        match ch.coil_state {
                            PoppetState::Closed => ("得电", rgb(0x7c2d12)),
                            PoppetState::Transition => ("线圈00", rgb(0x78350f)),
                            PoppetState::Conflict => ("冲突11", rgb(0x881337)),
                            _ => ("失电", rgb(0x262118)),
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
                            .h(px(20.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .items_center()
                            .justify_between()
                            .px_1()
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
                        ("限位待机", rgb(0x22252b))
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
                            .h(px(20.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .items_center()
                            .justify_between()
                            .px_1()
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
                            .h(px(20.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .items_center()
                            .justify_between()
                            .px_1()
                            .rounded_sm()
                            .bg(if active_cmd { rgb(0x78350f) } else { rgb(0x20232a) })
                            .text_xs()
                            .text_color(if active_cmd { rgb(0xfef3c7) } else { rgb(0x9ea4b0) })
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
                            .bg(if vl.firing { rgb(0x79c0b8) } else { rgb(0x22252b) })
                            .text_color(if vl.firing { rgb(0x111214) } else { rgb(0x6e7582) })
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

    let mut panel = div()
        .id("schematic-panel")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .max_h(px(500.0))
        .p_3()
        .rounded_lg()
        .bg(rgb(0x181a1e))
        .border_1()
        .border_color(rgb(0x282b32))
        .overflow_hidden()
        .child(header)
        .child(scroll_body);

    // 时序统计固定为面板底栏，不随分组列表滚动
    if !frame.groups.is_empty() {
        let has_offline = frame.groups.iter().any(|g| g.is_offline);
        let total_ch_fallback: usize = frame.groups.iter().map(|g| g.chambers.len()).sum();
        panel = panel.child(
            div()
                .flex_shrink_0()
                .pt_2()
                .border_t_1()
                .border_color(rgb(0x22252b))
                .child(render_timing_strip(
                    timing,
                    frame.is_preview,
                    has_offline,
                    total_ch_fallback,
                    frame.sample_ms,
                )),
        );
    }

    panel.into_any_element()
}
