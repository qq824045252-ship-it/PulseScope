use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::history::HistoryRing;
use crate::model::{BitBinding, BmsPointTable, DecodedFrame};
use crate::ui::{BtnStyle, PulseScopeApp, dark_btn};

const ANALOG_COLORS: [u32; 6] = [0xf59e0b, 0x34d399, 0x818cf8, 0x38bdf8, 0xf472b6, 0xa78bfa];
const MAX_ANALOG_TRACKS: usize = 6;

const CHAMBER_BUS_PALETTE: [(u32, u32); 6] = [
    (0x0c4a6e, 0x38bdf8), // cyan
    (0x3b0764, 0xa78bfa), // purple
    (0x064e3b, 0x34d399), // emerald
    (0x78350f, 0xfbbf24), // amber
    (0x831843, 0xf472b6), // pink
    (0x134e4a, 0x2dd4bf), // teal
];

#[derive(Clone)]
enum TrackKind {
    Analog(usize),
    // 点表常驻（非离线视图下独立展示点表中实际配置的线圈 / 限位信号）
    GlobalCoilOn,
    GlobalCoilOff,
    GlobalLimitClose,
    GlobalLimitOpen,
    // 离线分组内（严格按点表实际存在的信号独立成轨）
    GroupCoilOn(usize),
    GroupCoilOff(usize),
    GroupLimitClose(usize),
    GroupLimitOpen(usize),
    GroupCmdDown(usize),
    GroupCmdUp(usize),
    // 在线箱体总线 & 脉冲阀
    GroupChamberBus(usize),
    GroupPulse(usize),
}

#[derive(Clone)]
struct TrackDef {
    key: String,
    label: String,
    color: Rgba,
    is_analog: bool,
    live_text: String,
    kind: TrackKind,
}

/// 评估一对全局提升阀点位：(active_ch, all_rest_high, dropped_ch, any_conflict)
fn eval_global_pair(
    active_map: &BTreeMap<u16, BitBinding>,
    rest_map: &BTreeMap<u16, BitBinding>,
    frame: &DecodedFrame,
) -> (u16, bool, u16, bool) {
    let mut max_ch = 0u16;
    if let Some(&k) = active_map.keys().max() {
        max_ch = max_ch.max(k);
    }
    if let Some(&k) = rest_map.keys().max() {
        max_ch = max_ch.max(k);
    }
    let mut active_ch = 0u16;
    let mut all_rest = max_ch > 0;
    let mut dropped_ch = 0u16;
    let mut any_conflict = false;

    for ch in 1..=max_ch {
        let a = active_map.get(&ch).map(|b| {
            let w = frame.registers.get(&b.addr).copied().unwrap_or(0);
            let raw = ((w >> b.bit) & 1) == 1;
            if b.polarity_high { raw } else { !raw }
        });
        let r = rest_map.get(&ch).map(|b| {
            let w = frame.registers.get(&b.addr).copied().unwrap_or(0);
            let raw = ((w >> b.bit) & 1) == 1;
            if b.polarity_high { raw } else { !raw }
        });
        if a == Some(true) && active_ch == 0 {
            active_ch = ch;
        }
        if r == Some(false) {
            all_rest = false;
            if dropped_ch == 0 {
                dropped_ch = ch;
            }
        }
        if a == Some(true) && r == Some(true) {
            any_conflict = true;
            all_rest = false;
        }
        if rest_map.is_empty() && a == Some(true) {
            all_rest = false;
        }
    }
    (active_ch, all_rest, dropped_ch, any_conflict)
}

fn build_tracks(_table: &BmsPointTable, schema: Option<&DecodedFrame>) -> Vec<TrackDef> {
    let Some(f) = schema else {
        return Vec::new();
    };
    let mut out = Vec::new();

    // 1. 模拟量轨
    for (idx, a) in f.analogs.iter().take(MAX_ANALOG_TRACKS).enumerate() {
        let color = rgb(ANALOG_COLORS[idx % ANALOG_COLORS.len()]);
        out.push(TrackDef {
            key: format!("analog:{}", a.addr),
            label: format!("{}({})", a.name, a.addr),
            color,
            is_analog: true,
            live_text: if f.is_preview {
                "--".into()
            } else {
                a.val.to_string()
            },
            kind: TrackKind::Analog(idx),
        });
    }

    // 2. 分组数字轨（严格按用户在点表中勾选的信号生成，不再额外添加全局提升阀轨）
    for (gi, g) in f.groups.iter().enumerate() {
        let short = g.name.split('·').next().unwrap_or(&g.name).trim();
        if g.is_offline {
            if g.has_coil_on {
                out.push(TrackDef {
                    key: format!("g{}:coil_on", gi),
                    label: format!("{} 得电", short),
                    color: rgb(0xfb923c),
                    is_analog: false,
                    live_text: if f.is_preview {
                        "--".into()
                    } else if g.coil_conflict {
                        "冲突11".into()
                    } else if g.coil_on_ch > 0 {
                        format!("{}#得电", g.coil_on_ch)
                    } else {
                        "未得电".into()
                    },
                    kind: TrackKind::GroupCoilOn(gi),
                });
            }
            if g.has_coil_off {
                out.push(TrackDef {
                    key: format!("g{}:coil_off", gi),
                    label: format!("{} 失电", short),
                    color: rgb(0x818cf8),
                    is_analog: false,
                    live_text: if f.is_preview {
                        "--".into()
                    } else if g.coil_conflict {
                        "冲突11".into()
                    } else if g.coil_off_all_high {
                        "全失电".into()
                    } else {
                        format!("{}#失电降", g.coil_off_dropped_ch)
                    },
                    kind: TrackKind::GroupCoilOff(gi),
                });
            }
            if g.has_limit_close {
                out.push(TrackDef {
                    key: format!("g{}:limit_close", gi),
                    label: format!("{} 关到位", short),
                    color: rgb(0xf59e0b),
                    is_analog: false,
                    live_text: if f.is_preview {
                        "--".into()
                    } else if g.limit_conflict {
                        "冲突11".into()
                    } else if g.limit_close_ch > 0 {
                        format!("{}#关到位", g.limit_close_ch)
                    } else {
                        "未关".into()
                    },
                    kind: TrackKind::GroupLimitClose(gi),
                });
            }
            if g.has_limit_open {
                out.push(TrackDef {
                    key: format!("g{}:limit_open", gi),
                    label: format!("{} 开到位", short),
                    color: rgb(0x34d399),
                    is_analog: false,
                    live_text: if f.is_preview {
                        "--".into()
                    } else if g.limit_conflict {
                        "冲突11".into()
                    } else if g.limit_open_all_high {
                        "全开到位".into()
                    } else {
                        format!("{}#离开", g.limit_open_dropped_ch)
                    },
                    kind: TrackKind::GroupLimitOpen(gi),
                });
            }
            if g.has_cmd_down {
                out.push(TrackDef {
                    key: format!("g{}:cmd_down", gi),
                    label: format!("{} 下压", short),
                    color: rgb(0xfbbf24),
                    is_analog: false,
                    live_text: if g.cmd_down_ch > 0 {
                        format!("{}#", g.cmd_down_ch)
                    } else {
                        "0".into()
                    },
                    kind: TrackKind::GroupCmdDown(gi),
                });
            }
            if g.has_cmd_up {
                out.push(TrackDef {
                    key: format!("g{}:cmd_up", gi),
                    label: format!("{} 上拉", short),
                    color: rgb(0x2dd4bf),
                    is_analog: false,
                    live_text: if g.cmd_up_ch > 0 {
                        format!("{}#", g.cmd_up_ch)
                    } else {
                        "0".into()
                    },
                    kind: TrackKind::GroupCmdUp(gi),
                });
            }
        } else {
            out.push(TrackDef {
                key: format!("g{}:chamber", gi),
                label: format!("{} 箱体", short),
                color: rgb(0xa78bfa),
                is_analog: false,
                live_text: if f.is_preview {
                    "--".into()
                } else if g.active_ch_num > 0 {
                    format!("箱#{}", g.active_ch_num)
                } else {
                    "空闲".into()
                },
                kind: TrackKind::GroupChamberBus(gi),
            });
        }
        let has_pulse = g
            .chambers
            .first()
            .map(|c| !c.valves.is_empty())
            .unwrap_or(false)
            || g.pulse_addr_label != "-";
        if has_pulse {
            out.push(TrackDef {
                key: format!("g{}:pulse", gi),
                label: if g.is_offline {
                    "共用脉冲阀".into()
                } else {
                    format!("{} 脉冲阀", short)
                },
                color: rgb(0x38bdf8),
                is_analog: false,
                live_text: if f.is_preview {
                    "--".into()
                } else if g.active_pulse_val > 0 {
                    format!("V{}", g.active_pulse_val)
                } else {
                    "无".into()
                },
                kind: TrackKind::GroupPulse(gi),
            });
        }
    }

    out
}

/// 将一段连续的箱体编号序列聚合为 `(start_idx, end_idx_exclusive, ch_num)` 片段，供总线块居中文字标注
fn collect_bus_segments(
    frames: &[DecodedFrame],
    extract_ch: impl Fn(&DecodedFrame) -> u16,
) -> Vec<(usize, usize, u16)> {
    let mut segs = Vec::new();
    let mut cur_ch = 0u16;
    let mut cur_start = 0usize;
    for (idx, f) in frames.iter().enumerate() {
        let ch = extract_ch(f);
        if ch != cur_ch {
            if cur_ch > 0 {
                segs.push((cur_start, idx, cur_ch));
            }
            cur_ch = ch;
            cur_start = idx;
        }
    }
    if cur_ch > 0 {
        segs.push((cur_start, frames.len(), cur_ch));
    }
    segs
}

/// 收集“失电全高”连续区段，并用最近一次得电/跌落的箱号作为该段箱号标注
fn collect_off_segments(
    frames: &[DecodedFrame],
    extract: impl Fn(&DecodedFrame) -> (bool, u16, u16),
) -> Vec<(usize, usize, u16)> {
    let mut segs = Vec::new();
    let mut i = 0usize;
    while i < frames.len() {
        let (high, _, _) = extract(&frames[i]);
        if !high {
            i += 1;
            continue;
        }
        let start = i;
        while i < frames.len() && extract(&frames[i]).0 {
            i += 1;
        }
        let end = i;
        let mut ch = 0u16;
        let mut j = start;
        while j > 0 {
            j -= 1;
            let (_, on_ch, drop_ch) = extract(&frames[j]);
            if on_ch > 0 {
                ch = on_ch;
                break;
            }
            if drop_ch > 0 {
                ch = drop_ch;
                break;
            }
        }
        if ch == 0 {
            let mut j = end;
            while j < frames.len() {
                let (_, on_ch, drop_ch) = extract(&frames[j]);
                if on_ch > 0 {
                    ch = on_ch;
                    break;
                }
                if drop_ch > 0 {
                    ch = drop_ch;
                    break;
                }
                j += 1;
            }
        }
        segs.push((start, end, ch));
    }
    segs
}

/// 在波形画布上方用绝对像素坐标渲染总线块居中文字标签（箱#11 / #11），与 paint_tracks 几何完全一致
fn build_bus_label_overlay(
    tracks: &[TrackDef],
    frames: &[DecodedFrame],
    table: &BmsPointTable,
    slots: usize,
    plot_w: f32,
    plot_h: f32,
) -> impl IntoElement + use<> {
    let mut overlay = div()
        .absolute()
        .top_0()
        .left_0()
        .w(px((plot_w + 8.0).max(60.0)))
        .h(px(plot_h.max(40.0)));

    if frames.is_empty() || plot_w <= 1.0 || plot_h <= 1.0 || tracks.is_empty() {
        return overlay;
    }

    let step_x = plot_w / slots.max(1) as f32;
    let start_slot = slots.saturating_sub(frames.len());
    let total_tracks = tracks.len().max(1);
    let gap = 4.0f32;
    let avail_h = (plot_h - gap * (total_tracks as f32 + 1.0)).max(40.0);
    let track_h = avail_h / total_tracks as f32;

    for (ti, t) in tracks.iter().enumerate() {
        let cur_y = gap + (ti as f32) * (track_h + gap);

        // 脉冲阀轨：在每段喷吹柱顶部标注 Vn
        if let TrackKind::GroupPulse(gi) = &t.kind {
            let gi = *gi;
            let mut idx = 0usize;
            while idx < frames.len() {
                let v = frames
                    .get(idx)
                    .and_then(|f| f.groups.get(gi))
                    .map(|g| g.active_pulse_val)
                    .unwrap_or(0);
                if v == 0 {
                    idx += 1;
                    continue;
                }
                let start = idx;
                while idx < frames.len() {
                    let cur = frames
                        .get(idx)
                        .and_then(|f| f.groups.get(gi))
                        .map(|g| g.active_pulse_val)
                        .unwrap_or(0);
                    if cur != v {
                        break;
                    }
                    idx += 1;
                }
                let end = idx;
                let seg_x = 4.0 + step_x * (start_slot + start) as f32;
                let seg_w = step_x * (end - start) as f32;
                let max_v = frames
                    .last()
                    .and_then(|f| f.groups.get(gi))
                    .and_then(|g| g.chambers.first())
                    .map(|c| c.valves.len().max(1) as f32)
                    .unwrap_or(1.0);
                let norm = (v as f32 / max_v).clamp(0.18, 1.0);
                let bh = (track_h - 6.0) * norm;
                let bar_top = cur_y + track_h - 2.0 - bh;
                let mismatch = frames
                    .get(start)
                    .and_then(|f| f.groups.get(gi))
                    .map(|g| g.pulse_mismatch)
                    .unwrap_or(false);
                let lw = (seg_w + 12.0).max(20.0);
                let lx = (seg_x + (seg_w - lw) * 0.5).max(0.0);
                overlay = overlay.child(
                    div()
                        .absolute()
                        .left(px(lx))
                        .top(px(bar_top + 1.0))
                        .w(px(lw))
                        .h(px(12.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .font_semibold()
                        .text_color(if mismatch {
                            rgb(0xf8fafc)
                        } else {
                            rgb(0x020617)
                        })
                        .child(format!("V{}", v)),
                );
            }
            continue;
        }

        let (segs, prefix_wide) = match t.kind {
            TrackKind::GroupChamberBus(gi) => (
                collect_bus_segments(frames, |f| {
                    f.groups.get(gi).map(|g| g.active_ch_num).unwrap_or(0)
                }),
                "箱#",
            ),
            TrackKind::GroupCoilOn(gi) => (
                collect_bus_segments(frames, |f| {
                    f.groups.get(gi).map(|g| g.coil_on_ch).unwrap_or(0)
                }),
                "得#",
            ),
            TrackKind::GroupLimitClose(gi) => (
                collect_bus_segments(frames, |f| {
                    f.groups.get(gi).map(|g| g.limit_close_ch).unwrap_or(0)
                }),
                "关#",
            ),
            TrackKind::GlobalCoilOn => (
                collect_bus_segments(frames, |f| {
                    eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f).0
                }),
                "得#",
            ),
            TrackKind::GlobalLimitClose => (
                collect_bus_segments(frames, |f| {
                    eval_global_pair(&table.poppet_limit_close, &table.poppet_limit_open, f).0
                }),
                "关#",
            ),
            TrackKind::GroupCoilOff(gi) => (
                collect_off_segments(frames, |f| {
                    f.groups
                        .get(gi)
                        .map(|g| (g.coil_off_all_high, g.coil_on_ch, g.coil_off_dropped_ch))
                        .unwrap_or((false, 0, 0))
                }),
                "失#",
            ),
            TrackKind::GlobalCoilOff => (
                collect_off_segments(frames, |f| {
                    let (on_ch, all_off, drop_ch, _) =
                        eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f);
                    (all_off, on_ch, drop_ch)
                }),
                "失#",
            ),
            _ => (Vec::new(), ""),
        };

        for (s, e, ch) in segs {
            if ch == 0 {
                continue;
            }
            let seg_x = 4.0 + step_x * (start_slot + s) as f32;
            let seg_w = step_x * (e - s) as f32;
            if seg_w < 4.0 {
                continue;
            }
            let text = if seg_w >= 46.0 {
                format!("{}{}", prefix_wide, ch)
            } else if seg_w >= 24.0 {
                format!("#{}", ch)
            } else {
                format!("{}", ch)
            };
            let lw = seg_w.max(18.0);
            let lx = (seg_x + (seg_w - lw) * 0.5).max(0.0);
            overlay = overlay.child(
                div()
                    .absolute()
                    .left(px(lx))
                    .top(px(cur_y + 3.0))
                    .w(px(lw))
                    .h(px((track_h - 6.0).max(16.0)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .font_semibold()
                    .text_color(rgb(0xf8fafc))
                    .child(text),
            );
        }
    }

    overlay
}

/// 100% 全宽通栏示波器：支持每轨独立折叠、共用折叠栏、一键折叠模拟量、带序号文字的分色箱体总线与大高度显示
pub fn render_waveform(
    history: &HistoryRing,
    table: &BmsPointTable,
    preview: Option<&DecodedFrame>,
    window_slots: usize,
    expanded: bool,
    folded_tracks: &BTreeSet<String>,
    hover_sample: Option<usize>,
    plot_rect: Rc<Cell<(f32, f32, f32)>>,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let total = history.frames.len();
    let skip = total.saturating_sub(window_slots);
    let visible_frames: Vec<DecodedFrame> = history.frames.iter().skip(skip).cloned().collect();
    let schema = visible_frames.last().or(preview);

    let all_tracks = build_tracks(table, schema);
    let visible_tracks: Vec<TrackDef> = all_tracks
        .iter()
        .filter(|t| !folded_tracks.contains(&t.key))
        .cloned()
        .collect();
    let folded_list: Vec<TrackDef> = all_tracks
        .iter()
        .filter(|t| folded_tracks.contains(&t.key))
        .cloned()
        .collect();

    let analog_keys: Vec<String> = all_tracks
        .iter()
        .filter(|t| t.is_analog)
        .map(|t| t.key.clone())
        .collect();
    let all_analogs_folded =
        !analog_keys.is_empty() && analog_keys.iter().all(|k| folded_tracks.contains(k));

    let inspect_summary = hover_sample
        .and_then(|idx| visible_frames.get(idx))
        .map(format_frame_inspect)
        .unwrap_or_else(|| {
            if visible_frames.is_empty() {
                "未采集波形 · 连接 PLC 后实时滚动".to_string()
            } else {
                format!(
                    "已采样 {} / {} 拍 · 显示 {}/{} 轨 · 悬停可精查对齐",
                    visible_frames.len(),
                    window_slots,
                    visible_tracks.len(),
                    all_tracks.len()
                )
            }
        });

    let (_, cached_plot_w, cached_plot_h) = plot_rect.get();
    let bus_overlay = build_bus_label_overlay(
        &visible_tracks,
        &visible_frames,
        table,
        window_slots,
        cached_plot_w,
        cached_plot_h,
    );

    let count_for_hover = visible_frames.len();
    let frames_for_paint = visible_frames;
    let tracks_for_paint = visible_tracks.clone();
    let table_for_paint = table.clone();
    let plot_rect_for_paint = plot_rect.clone();
    let plot_rect_for_move = plot_rect;
    let visible_count = visible_tracks.len();

    let track_count = visible_tracks.len().max(1) as f32;
    let panel_h = if expanded {
        px((150.0 + track_count * 24.0).clamp(520.0, 720.0))
    } else {
        px((140.0 + track_count * 22.0).clamp(380.0, 600.0))
    };

    let mut controls = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(div().text_xs().text_color(rgb(0x38bdf8)).child(inspect_summary));

    if !analog_keys.is_empty() {
        let keys_clone = analog_keys.clone();
        controls = controls.child(
            dark_btn(
                "wave-fold-analogs",
                if all_analogs_folded {
                    "展开模拟量"
                } else {
                    "折叠模拟量"
                },
                if all_analogs_folded {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if all_analogs_folded {
                    for k in &keys_clone {
                        this.folded_tracks.remove(k);
                    }
                } else {
                    for k in &keys_clone {
                        this.folded_tracks.insert(k.clone());
                    }
                }
                cx.notify();
            })),
        );
    }

    controls = controls
        .child(
            dark_btn("wave-win", format!("{}拍", window_slots), BtnStyle::Ghost)
                .on_click(cx.listener(|this, _, _, cx| this.cycle_wave_window(cx))),
        )
        .child(
            dark_btn(
                "wave-expand",
                if expanded { "标准高度" } else { "放大波形" },
                if expanded {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.wave_expanded = !this.wave_expanded;
                cx.notify();
            })),
        )
        .child(
            dark_btn("wave-clear", "清空", BtnStyle::Ghost).on_click(cx.listener(
                |this, _, _, cx| {
                    this.history.clear_wave();
                    this.hover_sample = None;
                    cx.notify();
                },
            )),
        );

    let mut panel = div()
        .id("waveform-panel")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w_full()
        .h(panel_h)
        .p_3()
        .rounded_lg()
        .bg(rgb(0x111827))
        .border_1()
        .border_color(rgb(0x1f2937))
        .gap_1p5()
        .child(
            div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child("同步多轨时序波形 (全宽时间轴)"),
                )
                .child(controls),
        );

    // 共用折叠栏：展示已折叠轨道的实时数值芯片，点击即可恢复展开
    if !folded_list.is_empty() {
        let mut tray = div()
            .id("wave-folded-tray")
            .flex()
            .flex_row()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x0b1221))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child(format!("已折叠({}):", folded_list.len())),
            );

        for (i, t) in folded_list.iter().enumerate() {
            let key = t.key.clone();
            tray = tray.child(
                div()
                    .id(("unfold-chip", i))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(0x131f36))
                    .border_1()
                    .border_color(rgb(0x2e4470))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x1e293b)))
                    .text_xs()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.folded_tracks.remove(&key);
                        cx.notify();
                    }))
                    .child(div().text_color(t.color).child(t.label.clone()))
                    .child(div().text_color(rgb(0x94a3b8)).child(t.live_text.clone()))
                    .child(div().text_color(rgb(0x38bdf8)).child("+")),
            );
        }

        tray = tray.child(
            dark_btn("wave-unfold-all", "全部展开", BtnStyle::Ghost).on_click(cx.listener(
                |this, _, _, cx| {
                    this.folded_tracks.clear();
                    cx.notify();
                },
            )),
        );
        panel = panel.child(tray);
    }

    let mut label_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(210.0))
        .h_full()
        .py_1()
        .gap_1()
        .overflow_hidden();

    if visible_tracks.is_empty() {
        label_col = label_col.child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(0x64748b))
                .child("待导入点表"),
        );
    } else {
        for (i, t) in visible_tracks.iter().enumerate() {
            let key = t.key.clone();
            label_col = label_col.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_1()
                    .rounded_sm()
                    .bg(rgb(0x0b1221))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .child(div().text_xs().text_color(t.color).child(t.label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x94a3b8))
                                    .child(t.live_text.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(("fold-track", i))
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(rgb(0x1e293b))
                            .text_xs()
                            .text_color(rgb(0x94a3b8))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x334155)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if visible_count > 1 {
                                    this.folded_tracks.insert(key.clone());
                                    cx.notify();
                                }
                            }))
                            .child("折"),
                    ),
            );
        }
    }

    panel.child(
        div()
            .flex()
            .flex_row()
            .items_stretch()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(label_col)
            .child(
                div()
                    .id("wave-canvas-wrap")
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                        if count_for_hover == 0 {
                            return;
                        }
                        let (px_x, px_w, _) = plot_rect_for_move.get();
                        if px_w <= 1.0 {
                            return;
                        }
                        let rel_x = (f32::from(ev.position.x) - px_x).clamp(0.0, px_w);
                        let slot = ((rel_x / px_w) * window_slots as f32).floor() as usize;
                        let start_slot = window_slots.saturating_sub(count_for_hover);
                        if slot >= start_slot {
                            let idx = (slot - start_slot).min(count_for_hover - 1);
                            this.hover_sample = Some(idx);
                        } else {
                            this.hover_sample = None;
                        }
                        cx.notify();
                    }))
                    .child(
                        canvas(
                            move |_bounds, _window, _cx| frames_for_paint.clone(),
                            move |bounds, frames, window, _cx| {
                                paint_tracks(
                                    bounds,
                                    &frames,
                                    &table_for_paint,
                                    &tracks_for_paint,
                                    window_slots,
                                    hover_sample,
                                    &plot_rect_for_paint,
                                    window,
                                );
                            },
                        )
                        .w_full()
                        .h_full(),
                    )
                    .child(bus_overlay),
            ),
    )
}

fn format_frame_inspect(f: &DecodedFrame) -> String {
    let analog_part = f
        .analogs
        .iter()
        .take(3)
        .map(|a| format!("{}:{}", a.name, a.val))
        .collect::<Vec<_>>()
        .join(" ");
    let g_part = f
        .groups
        .iter()
        .map(|g| {
            let s = g.name.split('·').next().unwrap_or(&g.name).trim();
            let has_valves = g
                .chambers
                .first()
                .map(|c| !c.valves.is_empty())
                .unwrap_or(false);
            let pulse = if has_valves { format!("/V{}", g.active_pulse_val) } else { String::new() };
            if g.is_offline {
                let mut tags = Vec::new();
                if g.has_coil_on || g.has_coil_off {
                    tags.push(format!("得{}#", g.coil_on_ch));
                }
                if g.has_limit_open || g.has_limit_close {
                    tags.push(format!("关{}#", g.limit_close_ch));
                }
                format!("{}:{}{}", s, tags.join("/"), pulse)
            } else {
                format!("{}:{}#{}", s, g.active_ch_num, pulse)
            }
        })
        .collect::<Vec<_>>()
        .join(" | ");
    format!("#{} {} | {} | {}", f.tick, f.timestamp, analog_part, g_part)
}

fn paint_tracks(
    bounds: Bounds<Pixels>,
    frames: &[DecodedFrame],
    table: &BmsPointTable,
    tracks: &[TrackDef],
    slots: usize,
    hover_sample: Option<usize>,
    plot_rect: &Cell<(f32, f32, f32)>,
    window: &mut Window,
) {
    window.paint_quad(fill(bounds, rgb(0x090d16)));
    let plot_x = bounds.origin.x + px(4.0);
    let plot_w = (bounds.size.width - px(8.0)).max(px(60.0));
    plot_rect.set((f32::from(plot_x), f32::from(plot_w), f32::from(bounds.size.height)));

    if frames.is_empty() || tracks.is_empty() {
        return;
    }

    let step_x = plot_w / slots.max(1) as f32;
    let start_slot = slots.saturating_sub(frames.len());
    let total_tracks = tracks.len().max(1);

    let gap = px(4.0);
    let avail_h = (bounds.size.height - gap * (total_tracks as f32 + 1.0)).max(px(40.0));
    let track_h = avail_h / total_tracks as f32;
    let mut cur_y = bounds.origin.y + gap;

    for t in tracks {
        match t.kind {
            TrackKind::Analog(ai) => {
                let mut min_v = f32::MAX;
                let mut max_v = f32::MIN;
                for f in frames {
                    if let Some(a) = f.analogs.get(ai) {
                        let v = a.val as f32;
                        min_v = min_v.min(v);
                        max_v = max_v.max(v);
                    }
                }
                if min_v >= max_v {
                    min_v = (min_v - 10.0).max(0.0);
                    max_v = min_v + 20.0;
                } else {
                    let pad = (max_v - min_v) * 0.15;
                    min_v -= pad;
                    max_v += pad;
                }
                paint_analog(
                    window,
                    plot_x,
                    cur_y,
                    plot_w,
                    track_h,
                    step_x,
                    start_slot,
                    frames,
                    |f| f.analogs.get(ai).map(|a| a.val as f32).unwrap_or(0.0),
                    min_v,
                    max_v,
                    t.color,
                );
            }
            TrackKind::GlobalCoilOn => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        let (on_ch, _, _, conf) =
                            eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f);
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if on_ch > 0 {
                            Some((rgb(0x7c2d12), rgb(0xf97316)))
                        } else {
                            None
                        }
                    },
                );
            }
            TrackKind::GlobalCoilOff => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        let (_, all_off, _, conf) =
                            eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f);
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if all_off {
                            Some((rgb(0x1e1b4b), rgb(0x818cf8)))
                        } else {
                            None
                        }
                    },
                );
            }
            TrackKind::GlobalLimitClose => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        let (close_ch, _, _, conf) = eval_global_pair(
                            &table.poppet_limit_close,
                            &table.poppet_limit_open,
                            f,
                        );
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if close_ch > 0 {
                            Some((rgb(0x78350f), rgb(0xf59e0b)))
                        } else {
                            None
                        }
                    },
                );
            }
            TrackKind::GlobalLimitOpen => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        let (_, all_open, _, conf) = eval_global_pair(
                            &table.poppet_limit_close,
                            &table.poppet_limit_open,
                            f,
                        );
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if all_open {
                            Some((rgb(0x064e3b), rgb(0x10b981)))
                        } else {
                            None
                        }
                    },
                );
            }
            TrackKind::GroupCoilOn(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.coil_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.coil_on_ch > 0 {
                                Some((rgb(0x7c2d12), rgb(0xf97316)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupCoilOff(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.coil_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.coil_off_all_high {
                                Some((rgb(0x1e1b4b), rgb(0x818cf8)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupLimitClose(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.limit_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.limit_close_ch > 0 {
                                Some((rgb(0x78350f), rgb(0xf59e0b)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupLimitOpen(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.limit_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.limit_open_all_high {
                                Some((rgb(0x064e3b), rgb(0x10b981)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupCmdDown(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.cmd_down_ch > 0 {
                                Some((rgb(0x78350f), rgb(0xfbbf24)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupCmdUp(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, step_x, start_slot, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.cmd_up_ch > 0 {
                                Some((rgb(0x115e59), rgb(0x2dd4bf)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupChamberBus(gi) => {
                // 逻辑分析仪分色总线块：每切换箱体自动换色 + 顶部高亮条 + 清晰竖向切换边界
                window.paint_quad(fill(
                    Bounds::new(point(plot_x, cur_y), size(plot_w, track_h)),
                    rgb(0x0f172a),
                ));
                let mut prev_ch = 0u16;
                for (idx, f) in frames.iter().enumerate() {
                    let ch = f.groups.get(gi).map(|g| g.active_ch_num).unwrap_or(0);
                    let x = plot_x + step_x * (start_slot + idx) as f32;
                    let w = step_x + px(0.6);
                    if ch > 0 {
                        let (bg_hex, top_hex) =
                            CHAMBER_BUS_PALETTE[((ch - 1) as usize) % CHAMBER_BUS_PALETTE.len()];
                        window.paint_quad(fill(
                            Bounds::new(point(x, cur_y + px(3.0)), size(w, track_h - px(6.0))),
                            rgb(bg_hex),
                        ));
                        window.paint_quad(fill(
                            Bounds::new(point(x, cur_y + px(3.0)), size(w, px(2.5))),
                            rgb(top_hex),
                        ));
                        if ch != prev_ch {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(x, cur_y + px(3.0)),
                                    size(px(1.5), track_h - px(6.0)),
                                ),
                                rgb(top_hex),
                            ));
                        }
                    } else {
                        window.paint_quad(fill(
                            Bounds::new(point(x, cur_y + track_h - px(3.0)), size(w, px(1.5))),
                            rgb(0x334155),
                        ));
                    }
                    prev_ch = ch;
                }
            }
            TrackKind::GroupPulse(gi) => {
                window.paint_quad(fill(
                    Bounds::new(point(plot_x, cur_y), size(plot_w, track_h)),
                    rgb(0x0f172a),
                ));
                window.paint_quad(fill(
                    Bounds::new(point(plot_x, cur_y + track_h - px(1.0)), size(plot_w, px(1.0))),
                    rgb(0x1e293b),
                ));
                for (idx, f) in frames.iter().enumerate() {
                    if let Some(g) = f.groups.get(gi) {
                        if g.active_pulse_val > 0 {
                            let max_v = g
                                .chambers
                                .first()
                                .map(|c| c.valves.len().max(1) as f32)
                                .unwrap_or(1.0);
                            let norm = (g.active_pulse_val as f32 / max_v).clamp(0.18, 1.0);
                            let bh = (track_h - px(6.0)) * norm;
                            let by = cur_y + track_h - px(2.0) - bh;
                            let x = plot_x + step_x * (start_slot + idx) as f32;
                            let bw = (step_x - px(1.5)).max(px(2.0));
                            let c = if g.pulse_mismatch {
                                rgb(0xf43f5e)
                            } else {
                                rgb(0x38bdf8)
                            };
                            window.paint_quad(fill(Bounds::new(point(x, by), size(bw, bh)), c));
                        }
                    }
                }
            }
        }
        cur_y += track_h + gap;
    }

    if let Some(h_idx) = hover_sample {
        if h_idx < frames.len() {
            let hx = plot_x + step_x * (start_slot + h_idx) as f32 + step_x * 0.5;
            window.paint_quad(fill(
                Bounds::new(point(hx, bounds.origin.y), size(px(1.0), bounds.size.height)),
                rgba(0xe2e8f0aa),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_analog(
    window: &mut Window,
    x0: Pixels,
    y0: Pixels,
    w: Pixels,
    h: Pixels,
    step_x: Pixels,
    start_slot: usize,
    frames: &[DecodedFrame],
    extract: impl Fn(&DecodedFrame) -> f32,
    min_v: f32,
    max_v: f32,
    color: Rgba,
) {
    window.paint_quad(fill(Bounds::new(point(x0, y0), size(w, h)), rgb(0x0f172a)));
    if frames.len() < 2 {
        return;
    }
    let span = (max_v - min_v).max(1.0);
    let mut path = PathBuilder::stroke(px(1.8));
    for (idx, f) in frames.iter().enumerate() {
        let v = extract(f);
        let norm = ((v - min_v) / span).clamp(0.0, 1.0);
        let x = x0 + step_x * (start_slot + idx) as f32;
        let y = y0 + h - px(3.0) - (h - px(6.0)) * norm;
        if idx == 0 {
            path.move_to(point(x, y));
        } else {
            path.line_to(point(x, y));
        }
    }
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_digital_track(
    window: &mut Window,
    x0: Pixels,
    y0: Pixels,
    w: Pixels,
    h: Pixels,
    step_x: Pixels,
    start_slot: usize,
    frames: &[DecodedFrame],
    state_color: impl Fn(&DecodedFrame) -> Option<(Rgba, Rgba)>,
) {
    window.paint_quad(fill(Bounds::new(point(x0, y0), size(w, h)), rgb(0x0f172a)));
    for (idx, f) in frames.iter().enumerate() {
        let x = x0 + step_x * (start_slot + idx) as f32;
        if let Some((fill_c, top_c)) = state_color(f) {
            window.paint_quad(fill(
                Bounds::new(point(x, y0 + px(3.0)), size(step_x + px(0.5), h - px(6.0))),
                fill_c,
            ));
            window.paint_quad(fill(
                Bounds::new(point(x, y0 + px(3.0)), size(step_x + px(0.5), px(2.0))),
                top_c,
            ));
        } else {
            window.paint_quad(fill(
                Bounds::new(
                    point(x, y0 + h - px(3.0)),
                    size(step_x + px(0.5), px(1.5)),
                ),
                rgb(0x334155),
            ));
        }
    }
}
