use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::history::HistoryRing;
use crate::model::{BmsPointTable, DecodedFrame, EventKind, LogFilter};
use crate::point_config::CommonConfig;
use crate::ui::{
    BtnStyle, EditField, ICON_EXPORT_SVG, ICON_IMPORT_SVG, PulseScopeApp, RightTab, dark_btn,
    icon_btn,
};

/// 右侧浮动诊断抽屉：原始寄存器 | 变化流水（正序自动滚底） | 点表（Excel 点位 / 公共配置内切换）
pub fn render_right_drawer(
    frame: Option<&DecodedFrame>,
    table: &BmsPointTable,
    history: &HistoryRing,
    active_tab: RightTab,
    allow_live_write: bool,
    log_filter: LogFilter,
    log_scroll_handle: &ScrollHandle,
    pt_common_mode: bool,
    manual_config: &CommonConfig,
    config_error: Option<&str>,
    editing_field: Option<EditField>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let tab_header = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_1p5()
        .pb_2()
        .border_b_1()
        .border_color(rgb(0x1e293b))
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
                    RightTab::Registers => div()
                        .id("toggle-live-write")
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_xs()
                        .bg(if allow_live_write { rgb(0x881337) } else { rgb(0x1e293b) })
                        .border_1()
                        .border_color(if allow_live_write { rgb(0xf43f5e) } else { rgb(0x334155) })
                        .text_color(if allow_live_write { rgb(0xfecdd3) } else { rgb(0xfbbf24) })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_live_write(cx)))
                        .child(if allow_live_write { "FC06已解锁" } else { "只读" })
                        .into_any_element(),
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
                            icon_btn(
                                "pt-exp-top",
                                ICON_EXPORT_SVG,
                                "导出标准模板 (.xlsx)",
                                BtnStyle::Normal,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.export_excel(cx))),
                        )
                        .child(
                            icon_btn(
                                "pt-imp-top",
                                ICON_IMPORT_SVG,
                                "导入 Excel 点表 (.xlsx)",
                                BtnStyle::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.import_excel(cx))),
                        )
                        .into_any_element(),
                }),
        );

    let body = match active_tab {
        RightTab::Registers => {
            let mut reg_list = div()
                .id("reg-list-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .gap_2()
                .pt_2()
                .overflow_y_scroll();

            if let Some(frame) = frame {
                for desc in &frame.reg_descs {
                    let word = frame.registers.get(&desc.addr).copied().unwrap_or(0);
                    let addr = desc.addr;

                    let mut row = div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(0x0b0f17))
                        .border_1()
                        .border_color(rgb(0x1f2937))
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
                                        .child(div().text_color(rgb(0x38bdf8)).child(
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
                                                .bg(rgb(0x1e293b))
                                                .border_1()
                                                .border_color(rgb(0x334155))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(0x334155)))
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
                                                .bg(rgb(0x1e293b))
                                                .border_1()
                                                .border_color(rgb(0x334155))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(0x334155)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.adjust_word(addr, 1, cx);
                                                }))
                                                .child("+"),
                                        ),
                                ),
                        );

                    if desc.is_bitmap {
                        let mut bits = div().flex().flex_row().flex_wrap().items_start().gap_1();
                        for idx in 0..16u8 {
                            let bit_pos = idx;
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
                                    .bg(if is_on { rgb(0x0284c7) } else { rgb(0x111827) })
                                    .border_1()
                                    .border_color(if is_on { rgb(0x38bdf8) } else { rgb(0x1f2937) })
                                    .text_color(if is_on { rgb(0xf8fafc) } else { rgb(0x64748b) })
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
                        .bg(rgb(0x0b0f17))
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child("导入点表后，这里显示当前视图关联的 Holding Register 原始值与 16-bit 展开。未导入时可在右侧「点表 → 公共配置」中手动填写公共点位。"),
                );
            }
            reg_list.into_any_element()
        }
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
                    EventKind::Pulse => rgb(0x7dd3fc),
                    EventKind::Info => rgb(0x94a3b8),
                };
                log_list = log_list.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x0b0f17))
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
                        .bg(rgb(0x0b0f17))
                        .text_xs()
                        .text_color(rgb(0x64748b))
                        .child("暂无过程变化记录。联机后，每次提升阀开/关到位切换、脉冲阀喷吹及异常将从上往下自动追加。"),
                );
            }
            log_list.into_any_element()
        }
        RightTab::PointTable => {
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

            // 顶部：Excel 点位 / 公共配置 切换 + 同一位置的导出/导入图标
            let mode_bar = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            dark_btn(
                                "pt-mode-excel",
                                "Excel 点位",
                                if !pt_common_mode { BtnStyle::Primary } else { BtnStyle::Normal },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pt_common_mode = false;
                                this.editing_field = None;
                                cx.notify();
                            })),
                        )
                        .child(
                            dark_btn(
                                "pt-mode-common",
                                "公共配置",
                                if pt_common_mode { BtnStyle::Primary } else { BtnStyle::Normal },
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pt_common_mode = true;
                                this.editing_field = None;
                                this.config_error = None;
                                cx.notify();
                            })),
                        ),
                );

            if pt_common_mode {
                // 抽屉内嵌公共配置表单（不弹窗）：与 Excel 导入共用同一套配置项
                let mut rows = div()
                    .id("pt-cfg-rows")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_1()
                    .overflow_y_scroll();

                let mut last_cat = "";
                for (i, entry) in manual_config.entries.iter().enumerate() {
                    if entry.category != last_cat {
                        last_cat = entry.category;
                        rows = rows.child(
                            div()
                                .flex_shrink_0()
                                .pt_1p5()
                                .pb_0p5()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0x38bdf8))
                                .child(format!("── {} ──", entry.category)),
                        );
                    }

                    let id_addr = ("drawer-cfg-addr", i);
                    let id_span = ("drawer-cfg-span", i);
                    let mut row = div()
                        .flex()
                        .flex_row()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .w(px(112.0))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0xcbd5e1))
                                .child(entry.label.clone()),
                        )
                        .child(cfg_input(
                            id_addr,
                            EditField::CfgAddr(i),
                            if entry.kind.is_bitmap_signal() {
                                "地址:位"
                            } else {
                                "寄存器地址"
                            },
                            86.0,
                            &entry.addr,
                            editing_field,
                            cx,
                        ));

                    if entry.has_span() {
                        row = row.child(cfg_input(
                            id_span,
                            EditField::CfgSpan(i),
                            "数量",
                            46.0,
                            &entry.span,
                            editing_field,
                            cx,
                        ));
                        row = row.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x64748b))
                                .child(entry.span_hint),
                        );
                    }
                    rows = rows.child(row);
                }

                let mut common = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_2()
                    .child(mode_bar)
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("导入 Excel 后自动回填到这里方便修改；也可手动填写后应用生成点表。地址:位 例 40020:0 · 寄存器 例 40009"),
                    );

                if let Some(err) = config_error {
                    common = common.child(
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

                common = common
                    .child(rows)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                dark_btn("cfg-reset", "清空", BtnStyle::Ghost)
                                    .on_click(cx.listener(|this, _, _, cx| this.reset_manual_config(cx))),
                            )
                            .child(
                                dark_btn("cfg-reload", "从点表读取", BtnStyle::Normal)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reload_manual_config_from_table(cx)
                                    })),
                            )
                            .child(
                                dark_btn("cfg-apply", "应用配置", BtnStyle::Success)
                                    .flex_1()
                                    .on_click(cx.listener(|this, _, _, cx| this.apply_manual_config(cx))),
                            ),
                    );
                common.into_any_element()
            } else {
                let mut pt_list = div()
                    .id("pt-list-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_1()
                    .overflow_y_scroll();

                for r in &table.effective_rows {
                    pt_list = pt_list.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .bg(rgb(0x0b0f17))
                            .border_1()
                            .border_color(rgb(0x1e293b))
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().text_color(rgb(0xfbbf24)).child(r.addr_str.clone()))
                                    .child(div().text_color(rgb(0x38bdf8)).child(r.tag.clone())),
                            )
                            .child(div().text_xs().text_color(rgb(0xcbd5e1)).child(r.desc.clone())),
                    );
                }

                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_2()
                    .pt_2()
                    .child(mode_bar)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(0x0b0f17))
                            .border_1()
                            .border_color(rgb(0x1e293b))
                            .gap_1()
                            .text_xs()
                            .child(format!(
                                "点表: {}",
                                if table.is_empty() {
                                    "未加载"
                                } else {
                                    &table.source_name
                                }
                            ))
                            .child(div().text_color(rgb(0x94a3b8)).child(format!(
                                "有效点位 {} · 模拟量 {} · 分组 {} · 已启用 {}",
                                table.effective_rows.len(),
                                table.analogs.len(),
                                table.group_options.len(),
                                table.enabled_groups.len()
                            )))
                            .child(
                                div()
                                    .text_color(rgb(0x38bdf8))
                                    .child(format!("FC03 合并读段: {}", range_text)),
                            ),
                    )
                    .child({
                        let mut usage = div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(0x0b0f17))
                            .border_1()
                            .border_color(rgb(0x1e293b))
                            .gap_1p5()
                            .text_xs()
                            .child(div().text_color(rgb(0x94a3b8)).child(
                                "实际使用分组（导入点表后默认全部启用，取消勾选的分组不参与监控与波形）",
                            ));
                        if table.group_options.is_empty() {
                            usage = usage.child(div().text_color(rgb(0x64748b)).child("当前点表未识别到箱体/脉冲阀分组"));
                        } else {
                            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
                            for (gi, opt) in table.group_options.iter().enumerate() {
                                let enabled = table.enabled_groups.contains(&opt.key);
                                let key = opt.key.clone();
                                chips = chips.child(
                                    dark_btn(
                                        ("grp-use", gi),
                                        format!("{} {}", if enabled { "✓" } else { "○" }, opt.group.name),
                                        if enabled { BtnStyle::Primary } else { BtnStyle::Normal },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_group(&key, cx);
                                    })),
                                );
                            }
                            usage = usage.child(chips);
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
                                    .gap_1p5()
                                    .pt_1()
                                    .child(
                                        div()
                                            .text_color(rgb(0x94a3b8))
                                            .child(format!(
                                                "{} 提升阀线圈信号（可单独勾选）",
                                                opt.group.name
                                            )),
                                    );
                                for (si, (sig_key, sig_label)) in
                                    [(on_key, "得电"), (off_key, "失电")]
                                        .into_iter()
                                        .enumerate()
                                {
                                    let enabled = table.enabled_signals.contains(&sig_key);
                                    let addr_hint = match &opt.group.chamber_source {
                                        crate::model::ChamberSource::PoppetBitmap {
                                            coil_on,
                                            coil_off,
                                            ..
                                        } => {
                                            if si == 0 {
                                                coil_on.values().map(|b| b.addr).min()
                                            } else {
                                                coil_off.values().map(|b| b.addr).min()
                                            }
                                        }
                                        _ => None,
                                    }
                                    .map(|a| format!(" {}", a))
                                    .unwrap_or_default();
                                    let key = sig_key.clone();
                                    sig_row = sig_row.child(
                                        dark_btn(
                                            ("poppet-sig", gi * 10 + si),
                                            format!("{} {}{}", if enabled { "✓" } else { "○" }, sig_label, addr_hint),
                                            if enabled { BtnStyle::Primary } else { BtnStyle::Normal },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_signal(&key, cx);
                                        })),
                                    );
                                }
                                usage = usage.child(sig_row);
                            }
                            if !table.analogs.is_empty() {
                                let mut analog_row = div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .pt_1()
                                    .child(
                                        div()
                                            .text_color(rgb(0x94a3b8))
                                            .child("模拟量信号（可单独勾选）"),
                                    );
                                for (ai, a) in table.analogs.iter().enumerate() {
                                    let enabled = table.enabled_analogs.contains(&a.addr);
                                    let addr = a.addr;
                                    analog_row = analog_row.child(
                                        dark_btn(
                                            ("analog-use", ai),
                                            format!("{} {} ({})", if enabled { "✓" } else { "○" }, a.name, a.addr),
                                            if enabled { BtnStyle::Primary } else { BtnStyle::Normal },
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_analog(addr, cx);
                                        })),
                                    );
                                }
                                usage = usage.child(analog_row);
                            }
                        }
                        usage
                    })
                    .child(pt_list)
                    .into_any_element()
            }
        }
    };

    div()
        .id("diag-drawer-panel")
        .flex()
        .flex_col()
        .w(px(410.0))
        .h_full()
        .min_h(px(0.0))
        .p_3()
        .bg(rgb(0x0f172a))
        .border_l_1()
        .border_color(rgb(0x334155))
        .overflow_hidden()
        .child(tab_header)
        .child(body)
}

/// 抽屉内公共配置输入框：点击后进入编辑态（由 PulseScopeApp::handle_key_down 处理输入）
fn cfg_input(
    id: (&'static str, usize),
    field: EditField,
    placeholder: &'static str,
    width: f32,
    raw: &str,
    editing_field: Option<EditField>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let active = editing_field == Some(field);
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
        .bg(rgb(0x0b0f17))
        .border_1()
        .border_color(if active { rgb(0x38bdf8) } else { rgb(0x334155) })
        .text_xs()
        .text_color(if raw_empty {
            rgb(0x64748b)
        } else {
            rgb(0xf8fafc)
        })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.editing_field = Some(field);
            window.focus(&this.focus_handle, cx);
            cx.notify();
        }))
        .child(display)
}
