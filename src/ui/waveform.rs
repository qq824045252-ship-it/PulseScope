use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui_kit::base::StyledExt;
use gpui_kit::*;

use crate::history::HistoryRing;
use crate::model::{BitBinding, BmsPointTable, ChamberSource, DecodedFrame, GroupSnapshot};
use crate::ui::{BtnStyle, ICON_DISABLE_SVG, ICON_FOLD_SVG, PulseScopeApp, dark_btn};

const ANALOG_COLORS: [u32; 6] = [0xf59e0b, 0x34d399, 0xd99b38, 0x79c0b8, 0xf472b6, 0xa78bfa];
const MAX_ANALOG_TRACKS: usize = 6;

const CHAMBER_BUS_PALETTE: [(u32, u32); 6] = [
    (0x0c4a6e, 0x79c0b8), // cyan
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
    /// 点击「不启用」时执行的动作，与右侧诊断抽屉「点表」取消勾选完全一致
    disable: Option<DisableAction>,
}

/// 波形轨「不启用」按钮对应的点表取消勾选动作
#[derive(Clone)]
pub enum DisableAction {
    /// 取消勾选某个模拟量信号
    Analog(u16),
    /// 取消勾选提升阀线圈信号（`poppet_on` / `poppet_off` 或按分组隔离的 `<group>:poppet_on`）
    Signal(String),
    /// 取消勾选某个分组（提升阀 / A列箱体 / B列箱体 / 左岸 / 右岸 / 箱体）
    Group(String),
}

/// 当前视图实际生效的分组候选 key（顺序与 `BmsPointTable::refresh_dynamic_views` 生成的视图分组一致）
fn enabled_group_keys(table: &BmsPointTable) -> Vec<String> {
    let mut keys = Vec::new();
    for opt in &table.group_options {
        if !table.enabled_groups.contains(&opt.key) {
            continue;
        }
        if matches!(opt.group.chamber_source, ChamberSource::PoppetBitmap { .. }) {
            // 与 refresh_dynamic_views 相同：线圈信号全部取消且无其他信号时该分组不生成
            let has_any = match &opt.group.chamber_source {
                ChamberSource::PoppetBitmap {
                    coil_on,
                    coil_off,
                    limit_open,
                    limit_close,
                    cmd_down,
                    cmd_up,
                } => {
                    let (on_key, off_key) = crate::model::poppet_signal_keys(&opt.key);
                    (table.enabled_signals.contains(&on_key) && !coil_on.is_empty())
                        || (table.enabled_signals.contains(&off_key) && !coil_off.is_empty())
                        || !limit_open.is_empty()
                        || !limit_close.is_empty()
                        || !cmd_down.is_empty()
                        || !cmd_up.is_empty()
                }
                _ => true,
            };
            if !has_any {
                continue;
            }
        }
        keys.push(opt.key.clone());
    }
    keys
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

fn build_tracks(table: &BmsPointTable, schema: Option<&DecodedFrame>) -> Vec<TrackDef> {
    let Some(f) = schema else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let group_keys = enabled_group_keys(table);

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
            disable: Some(DisableAction::Analog(a.addr)),
        });
    }

    // 2. 分组数字轨（严格按用户在点表中勾选的信号生成，不再额外添加全局提升阀轨）
    for (gi, g) in f.groups.iter().enumerate() {
        let short = g.name.split('·').next().unwrap_or(&g.name).trim();
        let group_key = group_keys.get(gi).cloned();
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
                    disable: group_key
                        .as_deref()
                        .map(|k| DisableAction::Signal(crate::model::poppet_signal_keys(k).0)),
                });
            }
            if g.has_coil_off {
                out.push(TrackDef {
                    key: format!("g{}:coil_off", gi),
                    label: format!("{} 失电", short),
                    color: rgb(0xd99b38),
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
                    disable: group_key
                        .as_deref()
                        .map(|k| DisableAction::Signal(crate::model::poppet_signal_keys(k).1)),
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
                    disable: group_key.clone().map(DisableAction::Group),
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
                    disable: group_key.clone().map(DisableAction::Group),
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
                    disable: group_key.clone().map(DisableAction::Group),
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
                    disable: group_key.clone().map(DisableAction::Group),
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
                disable: group_key.clone().map(DisableAction::Group),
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
                label: format!("{} 脉冲阀", short),
                color: rgb(0x79c0b8),
                is_analog: false,
                live_text: if f.is_preview {
                    "--".into()
                } else if !g.active_pulse_vals.is_empty() {
                    format!(
                        "V{}",
                        g.active_pulse_vals
                            .iter()
                            .map(|v| v.to_string())
                            .collect::<Vec<_>>()
                            .join("+")
                    )
                } else if g.active_pulse_val > 0 {
                    format!("V{}", g.active_pulse_val)
                } else {
                    "无".into()
                },
                kind: TrackKind::GroupPulse(gi),
                disable: group_key.clone().map(DisableAction::Group),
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

/// 取某分组在某一拍的全部动作脉冲阀号（严格按实际信号，不依赖箱体状态）
fn pulse_vals_of(g: &GroupSnapshot) -> Vec<u16> {
    if !g.active_pulse_vals.is_empty() {
        g.active_pulse_vals.clone()
    } else if g.active_pulse_val > 0 {
        vec![g.active_pulse_val]
    } else {
        Vec::new()
    }
}
/// 轨道行内的小号幽灵图标按钮（无边框，悬停高亮）
fn track_icon_btn(
    id: impl Into<ElementId>,
    icon_svg: &'static [u8],
    tip: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .w(px(20.0))
        .h(px(20.0))
        .rounded_sm()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x22252b)))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
        })
        .child(svg().data(icon_svg).size(px(12.0)).text_color(rgb(0x6e7582)))
}

/// 同拍多阀上下叠加的绘制顺序：阀号大的在上、小的在下（低位阀靠底，高位阀靠顶）。
fn pulse_stack_order(vals: &[u16]) -> Vec<u16> {
    let mut v = vals.to_vec();
    v.sort_unstable_by(|a, b| b.cmp(a));
    v
}

/// 当前可见拍内某脉冲阀轨的最大同拍动作阀数（至少为 1）。
fn pulse_track_max_sim(frames: &[DecodedFrame], gi: usize) -> usize {
    frames
        .iter()
        .filter_map(|f| f.groups.get(gi))
        .map(|g| pulse_vals_of(g).len())
        .max()
        .unwrap_or(1)
        .max(1)
}

/// 脉冲阀轨内单条阀带的固定高度：可用轨高按该轨最大同拍动作阀数等分。
///
/// 每条阀带高度恒定，同拍 n 个阀上下叠加后的总块高为 `n * band_h`，
/// 因此 3 个阀同拍动作的块高明显大于 2 个阀（不再都撑满整轨）。
fn pulse_band_height(track_h: f32, max_sim: usize) -> f32 {
    let avail_h = (track_h - 6.0).max(4.0);
    avail_h / max_sim.max(1) as f32
}

/// 同拍 n 个阀上下叠加时，第 i 条阀带（0 = 最上层）的顶部 y 坐标（相对轨顶）。
///
/// 所有块统一从轨底边对齐向上生长：块底固定在 `track_h - 3.0`，
/// 因此 2 阀块与 3 阀块底边齐平，3 阀块向上多出一层。
fn pulse_band_top(track_h: f32, band_h: f32, n: usize, i: usize) -> f32 {
    track_h - 3.0 - band_h * (n.saturating_sub(i)) as f32
}

/// 各轨高度（像素）：脉冲阀轨在存在同拍多阀（Bitmap 多位同时置位）时按最大同时动作阀数加权，
/// 为上下叠加的每条固定高度阀带预留可读空间；其余轨等分剩余高度。
fn track_heights(tracks: &[TrackDef], frames: &[DecodedFrame], plot_h: f32) -> Vec<f32> {
    let gap = 4.0f32;
    let total_tracks = tracks.len().max(1);
    let avail_h = (plot_h - gap * (total_tracks as f32 + 1.0)).max(40.0);
    let weights: Vec<f32> = tracks
        .iter()
        .map(|t| match &t.kind {
            TrackKind::GroupPulse(gi) => (pulse_track_max_sim(frames, *gi) as f32 * 0.8).max(1.0),
            _ => 1.0,
        })
        .collect();
    let sum: f32 = weights.iter().sum::<f32>().max(0.001);
    let unit = avail_h / sum;
    weights.iter().map(|w| unit * w).collect()
}

/// 在波形画布上方用绝对像素坐标渲染总线块居中文字标签（箱#11 / #11），与 paint_tracks 几何完全一致

/// 波形实时时间轴坐标映射：将样本按真实 `sample_ms` 线性映射到右侧对齐的 `[t_end - period_ms, t_end]` 窗口内。
#[derive(Clone, Copy, Debug)]
struct TimeAxisLayout {
    t_start_ms: f64,
    period_ms: f64,
    fallback_step_ms: f64,
}

impl TimeAxisLayout {
    fn from_frames(frames: &[DecodedFrame], period_secs: u64) -> Self {
        Self::from_window(frames, period_secs, None)
    }

    fn from_window(frames: &[DecodedFrame], period_secs: u64, view_end_ms: Option<u64>) -> Self {
        let period_ms = (period_secs.max(1) as f64) * 1000.0;
        let fallback_step_ms = estimate_step_ms(frames);
        let t_end_ms = view_end_ms
            .map(|ms| ms as f64 + fallback_step_ms)
            .or_else(|| {
                frames
                    .last()
                    .map(|f| f.sample_ms as f64 + fallback_step_ms)
            })
            .unwrap_or(period_ms);
        Self {
            t_start_ms: t_end_ms - period_ms,
            period_ms,
            fallback_step_ms,
        }
    }

    fn span_px(&self, frames: &[DecodedFrame], start_idx: usize, end_idx: usize, plot_w: f32) -> (f32, f32) {
        if frames.is_empty() || start_idx >= frames.len() || end_idx <= start_idx {
            return (0.0, 0.0);
        }
        let t0 = frames[start_idx].sample_ms as f64;
        let last_i = (end_idx - 1).min(frames.len() - 1);
        let t_last = frames[last_i].sample_ms as f64;
        let t1 = frames
            .get(end_idx)
            .map(|f| (f.sample_ms as f64).min(t_last + self.fallback_step_ms * 3.0))
            .unwrap_or(t_last + self.fallback_step_ms);
        let x0 = (((t0 - self.t_start_ms) / self.period_ms).clamp(0.0, 1.0) as f32) * plot_w;
        let x1 = (((t1 - self.t_start_ms) / self.period_ms).clamp(0.0, 1.0) as f32) * plot_w;
        (x0, (x1 - x0).max(1.5))
    }

    fn sample_px(&self, frames: &[DecodedFrame], idx: usize, plot_w: f32) -> (f32, f32) {
        self.span_px(frames, idx, idx + 1, plot_w)
    }
}

fn find_nearest_sample_at_x(
    axis: TimeAxisLayout,
    sample_ms: &[u64],
    rel_x: f32,
    plot_w: f32,
) -> Option<usize> {
    if sample_ms.is_empty() || plot_w <= 1.0 {
        return None;
    }
    let frac = (rel_x / plot_w).clamp(0.0, 1.0) as f64;
    let target_ms = axis.t_start_ms + frac * axis.period_ms;
    if target_ms < sample_ms[0] as f64 - axis.fallback_step_ms * 0.5 {
        return None;
    }
    let mut best_idx = 0usize;
    let mut best_dist = f64::MAX;
    for (i, &ms) in sample_ms.iter().enumerate() {
        let d = (ms as f64 - target_ms).abs();
        if d < best_dist {
            best_dist = d;
            best_idx = i;
        }
    }
    Some(best_idx)
}

fn estimate_step_ms(frames: &[DecodedFrame]) -> f64 {
    if frames.len() < 2 {
        return 200.0;
    }
    let mut diffs: Vec<u64> = frames
        .windows(2)
        .filter_map(|w| {
            let d = w[1].sample_ms.saturating_sub(w[0].sample_ms);
            (d > 0 && d <= 5_000).then_some(d)
        })
        .collect();
    if diffs.is_empty() {
        return 200.0;
    }
    diffs.sort_unstable();
    (diffs[diffs.len() / 2] as f64).clamp(50.0, 2000.0)
}

/// 相邻两帧采样间隔超过正常步长 3 倍（断线/暂停空档）时视为不连续，脉冲区段不得跨空档合并。
fn is_discontinuous_sample_gap(prev_ms: u64, cur_ms: u64, fallback_step_ms: f64) -> bool {
    cur_ms.saturating_sub(prev_ms) as f64 > fallback_step_ms * 3.0
}

pub(crate) fn parse_hms_ms(ts: &str) -> Option<i64> {
    let trimmed = ts.trim();
    let (hms, ms_part) = match trimmed.split_once('.') {
        Some((l, r)) => (l, r),
        None => (trimmed, "0"),
    };
    let mut parts = hms.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next()?.parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&s) {
        return None;
    }
    let ms: i64 = ms_part.get(..3).unwrap_or(ms_part).parse().unwrap_or(0);
    Some(((h * 3600 + m * 60 + s) * 1000) + ms.clamp(0, 999))
}

pub(crate) fn format_hms_from_day_ms(day_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let wrapped = day_ms.rem_euclid(DAY_MS);
    let total_secs = wrapped / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

pub(crate) fn build_realtime_axis_ticks(
    latest_ts: Option<&str>,
    period_secs: u64,
    tick_count: usize,
) -> Vec<String> {
    build_realtime_axis_ticks_with_pan(latest_ts, period_secs, 0, tick_count)
}

pub(crate) fn build_realtime_axis_ticks_with_pan(
    latest_ts: Option<&str>,
    period_secs: u64,
    pan_ms: u64,
    tick_count: usize,
) -> Vec<String> {
    let count = tick_count.max(2);
    let base_end_ms = latest_ts
        .and_then(parse_hms_ms)
        .unwrap_or_else(|| {
            let now_str = chrono::Local::now().format("%H:%M:%S.%3f").to_string();
            parse_hms_ms(&now_str).unwrap_or(0)
        });
    let end_ms = base_end_ms - (pan_ms as i64);
    let period_ms = (period_secs.max(1) as i64) * 1000;
    (0..count)
        .map(|i| {
            let frac = i as f64 / (count - 1) as f64;
            let offset = ((1.0 - frac) * period_ms as f64).round() as i64;
            format_hms_from_day_ms(end_ms - offset)
        })
        .collect()
}

fn build_bus_label_overlay(
    tracks: &[TrackDef],
    frames: &[DecodedFrame],
    table: &BmsPointTable,
    period_secs: u64,
    view_end_ms: Option<u64>,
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

    let axis = TimeAxisLayout::from_window(frames, period_secs, view_end_ms);
    let gap = 4.0f32;
    let heights = track_heights(tracks, frames, plot_h);

    for (ti, t) in tracks.iter().enumerate() {
        let track_h = heights[ti];
        let cur_y = gap + heights[..ti].iter().sum::<f32>() + gap * ti as f32;

        // 脉冲阀轨：
        // - 柱宽统一为整拍宽度，相邻拍首尾相接（无间隔切换自然连成一片），只有停顿拍才留空隙；
        // - Bitmap 同拍多阀上下叠加：每个阀占一条整宽横带，各自居中标注自己的阀号；
        // - 每条横带高度固定（轨高 / 最大同拍阀数），总块高随动作阀数线性增长；
        // - 叠放顺序：阀号大的在上、阀号小的在下（低位阀靠底，高位阀靠顶）；
        // - 同一阀连续多拍合并为一个区段，只标一次阀号，保证数字清晰可读。
        if let TrackKind::GroupPulse(gi) = &t.kind {
            let gi = *gi;
            let vals_at = |idx: usize| -> Vec<u16> {
                frames
                    .get(idx)
                    .and_then(|f| f.groups.get(gi))
                    .map(pulse_vals_of)
                    .unwrap_or_default()
            };
            let max_sim = pulse_track_max_sim(frames, gi);
            let band_h = pulse_band_height(track_h, max_sim);
            let mut idx = 0usize;
            while idx < frames.len() {
                let vals = vals_at(idx);
                if vals.is_empty() {
                    idx += 1;
                    continue;
                }
                let start = idx;
                while idx < frames.len() && vals_at(idx) == vals {
                    if idx > start
                        && is_discontinuous_sample_gap(
                            frames[idx - 1].sample_ms,
                            frames[idx].sample_ms,
                            axis.fallback_step_ms,
                        )
                    {
                        break;
                    }
                    idx += 1;
                }
                let end = idx;
                let (rel_x, seg_w) = axis.span_px(frames, start, end, plot_w);
                let seg_x = 4.0 + rel_x;
                let mismatch = frames
                    .get(start)
                    .and_then(|f| f.groups.get(gi))
                    .map(|g| g.pulse_mismatch)
                    .unwrap_or(false);
                let draw_vals = pulse_stack_order(&vals);
                let n = draw_vals.len();
                for (i, v) in draw_vals.iter().enumerate() {
                    let lbl = format!("{}", v);
                    let digits = lbl.len() as f32;
                    // 字号同时受区段宽度与横带高度约束，保证数字完整落在块内；
                    // 区段极窄（单拍）时允许略超出 1px，仍保持可读。
                    let width_font = (seg_w + 2.0) / (digits * 0.62);
                    let height_font = ((band_h - 1.0).max(4.0)) / 1.2;
                    let font = width_font.min(height_font).clamp(5.0, 10.0);
                    let line_h = font * 1.2;
                    let text_w = digits * font * 0.62;
                    let lw = seg_w.max(text_w);
                    let lx = seg_x + (seg_w - lw) * 0.5;
                    let band_top = cur_y + pulse_band_top(track_h, band_h, n, i);
                    let label_top = band_top + (band_h - line_h) * 0.5;
                    overlay = overlay.child(
                        div()
                            .absolute()
                            .left(px(lx))
                            .top(px(label_top))
                            .w(px(lw))
                            .h(px(line_h))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(font))
                            .font_semibold()
                            .text_color(if mismatch {
                                rgb(0xf3f4f6)
                            } else {
                                rgb(0x111214)
                            })
                            .child(lbl),
                    );
                }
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
            TrackKind::GroupCoilOff(gi) => {
                let dropped = collect_bus_segments(frames, |f| {
                    f.groups.get(gi).map(|g| g.coil_off_dropped_ch).unwrap_or(0)
                });
                if !dropped.is_empty() {
                    (dropped, "失#")
                } else {
                    (
                        collect_off_segments(frames, |f| {
                            f.groups
                                .get(gi)
                                .map(|g| (g.coil_off_all_high, g.coil_on_ch, g.coil_off_dropped_ch))
                                .unwrap_or((false, 0, 0))
                        }),
                        "失#",
                    )
                }
            }
            TrackKind::GlobalCoilOff => {
                let dropped = collect_bus_segments(frames, |f| {
                    eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f).2
                });
                if !dropped.is_empty() {
                    (dropped, "失#")
                } else {
                    (
                        collect_off_segments(frames, |f| {
                            let (on_ch, all_off, drop_ch, _) =
                                eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f);
                            (all_off, on_ch, drop_ch)
                        }),
                        "失#",
                    )
                }
            }
            TrackKind::GroupLimitOpen(gi) => (
                collect_bus_segments(frames, |f| {
                    f.groups
                        .get(gi)
                        .map(|g| g.limit_open_dropped_ch)
                        .unwrap_or(0)
                }),
                "离开#",
            ),
            TrackKind::GlobalLimitOpen => (
                collect_bus_segments(frames, |f| {
                    eval_global_pair(&table.poppet_limit_close, &table.poppet_limit_open, f).2
                }),
                "离开#",
            ),
            _ => (Vec::new(), ""),
        };

        for (s, e, ch) in segs {
            if ch == 0 {
                continue;
            }
            let (rel_x, seg_w) = axis.span_px(frames, s, e, plot_w);
            let seg_x = 4.0 + rel_x;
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
                    .text_color(rgb(0xf3f4f6))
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
    period_secs: u64,
    pan_ms: u64,
    wave_dragging: bool,
    can_pause: bool,
    paused: bool,
    window_editing: bool,
    window_input: &str,
    expanded: bool,
    folded_tracks: &BTreeSet<String>,
    hover_sample: Option<usize>,
    plot_rect: Rc<Cell<(f32, f32, f32)>>,
    cx: &mut Context<PulseScopeApp>,
) -> AnyElement {
    let period_ms = period_secs.max(1).saturating_mul(1000);
    let latest_sample_ms = history.frames.back().map(|f| f.sample_ms);
    let oldest_sample_ms = history.frames.front().map(|f| f.sample_ms);
    let eff_pan_ms = match (oldest_sample_ms, latest_sample_ms) {
        (Some(first), Some(last)) => {
            let max_pan = last.saturating_sub(first).saturating_sub(period_ms);
            pan_ms.min(max_pan)
        }
        _ => 0,
    };
    let view_end_ms = latest_sample_ms.map(|last| last.saturating_sub(eff_pan_ms));
    let visible_frames: Vec<DecodedFrame> = if let Some(end_ms) = view_end_ms {
        let cutoff = end_ms.saturating_sub(period_ms);
        history
            .frames
            .iter()
            .filter(|f| f.sample_ms >= cutoff && f.sample_ms <= end_ms)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let schema = visible_frames
        .last()
        .or_else(|| history.frames.back())
        .or(preview);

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

    // 空态提示（仅在没有可绘制帧时使用，不再在波形标题栏重复展示顶部已有的实时数值）
    let empty_hint = if visible_frames.is_empty() {
        if table.is_empty() {
            "未导入点表 · 连接后可导入 Excel 或手动配置公共点位".to_string()
        } else {
            "未采集波形 · 连接 PLC 后实时滚动".to_string()
        }
    } else {
        String::new()
    };

    let (_, cached_plot_w, cached_plot_h) = plot_rect.get();
    // 左侧轨道标签行高与右侧画布轨道高度使用同一套 `track_heights` 计算，
    // 保证脉冲阀轨加权变高时标签行与波形轨道逐行对齐（不会错位误点）。
    let label_heights = track_heights(&visible_tracks, &visible_frames, cached_plot_h);
    let bus_overlay = build_bus_label_overlay(
        &visible_tracks,
        &visible_frames,
        table,
        period_secs,
        view_end_ms,
        cached_plot_w,
        cached_plot_h,
    );

    let show_empty_body = history.frames.is_empty() && all_tracks.is_empty();
    let latest_ts_str = history.frames.back().map(|f| f.timestamp.clone());
    let hover_ts_str = hover_sample
        .and_then(|idx| visible_frames.get(idx))
        .map(|f| f.timestamp.clone());
    let axis_ticks =
        build_realtime_axis_ticks_with_pan(latest_ts_str.as_deref(), period_secs, eff_pan_ms, 5);
    let hover_axis = TimeAxisLayout::from_window(&visible_frames, period_secs, view_end_ms);
    let hover_sample_ms: Vec<u64> = visible_frames.iter().map(|f| f.sample_ms).collect();
    let frames_for_paint = visible_frames;
    let tracks_for_paint = visible_tracks.clone();
    let table_for_paint = table.clone();
    let plot_rect_for_paint = plot_rect.clone();
    let plot_rect_for_wheel = plot_rect.clone();
    let plot_rect_for_axis_wheel = plot_rect.clone();
    let plot_rect_for_move = plot_rect;
    let visible_count = visible_tracks.len();

    // 多波形面板取消固定限高：由外层 flex_1 动态填满实际工况下方全部剩余空间

    let empty_hint_for_body = empty_hint.clone();
    let mut controls = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap_1p5();

    // 关闭 / 启动模拟量：与诊断抽屉「点表」中勾选 / 取消模拟量信号效果一致
    let any_analog_enabled = table
        .analogs
        .iter()
        .any(|a| table.enabled_analogs.contains(&a.addr));
    if !table.analogs.is_empty() {
        controls = controls.child(
            dark_btn(
                "wave-toggle-analogs",
                if any_analog_enabled {
                    "关闭模拟量"
                } else {
                    "启动模拟量"
                },
                if any_analog_enabled {
                    BtnStyle::Normal
                } else {
                    BtnStyle::Primary
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_all_analogs_enabled(!any_analog_enabled, cx);
            })),
        );
    }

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

    // 坐标轴周期（秒）：点击可直接输入任意正整数秒数
    let win_display = if window_editing {
        format!("{}|", window_input)
    } else {
        format!("{}s", period_secs)
    };
    let win_border = if window_editing {
        rgb(0x79c0b8)
    } else {
        rgb(0x333740)
    };
    let win_text_color = if window_editing {
        rgb(0xf3f4f6)
    } else {
        rgb(0xd0d4dc)
    };
    if eff_pan_ms > 0 {
        controls = controls.child(
            dark_btn("wave-back-live", "回实时", BtnStyle::Primary).on_click(cx.listener(
                |this, _, _, cx| {
                    this.wave_pan_ms = 0;
                    this.wave_dragging = false;
                    this.hover_sample = None;
                    cx.notify();
                },
            )),
        );
    }
    if can_pause {
        controls = controls.child(
            dark_btn(
                "wave-pause",
                if paused { "继续" } else { "暂停" },
                if paused {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Normal
                },
            )
            .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
        );
    }
    controls = controls
        .child(
            dark_btn(
                "wave-expand",
                if expanded { "恢复分屏" } else { "全屏波形" },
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
                    this.wave_pan_ms = 0;
                    this.wave_dragging = false;
                    cx.notify();
                },
            )),
        )
        .child(
            div()
                .id("wave-win")
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(0x131519))
                .border_1()
                .border_color(win_border)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x20232a)))
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(
                        "坐标轴周期（秒）：点击直接输入任意正整数秒数（如 15 / 30 / 60 / 300），Enter 确认，Esc 取消",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_wave_window_edit(cx);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x6e7582))
                        .child("坐标轴周期"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(win_text_color)
                        .child(win_display),
                ),
        );

    let mut panel = div()
        .id("waveform-panel")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(180.0))
        .w_full()
        .p_3()
        .rounded_lg()
        .bg(rgb(0x181a1e))
        .border_1()
        .border_color(rgb(0x282b32))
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
                        .truncate()
                        .child("同步多轨时序波形 (实时时间轴)"),
                )
                .child(controls),
        );

    if show_empty_body {
        return panel
            .child(render_waveform_empty_body(
                table,
                empty_hint_for_body,
                cx,
            ))
            .into_any_element();
    }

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
            .bg(rgb(0x131519))
            .border_1()
            .border_color(rgb(0x1e2d4a))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x6e7582))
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
                    .bg(rgb(0x20232a))
                    .border_1()
                    .border_color(rgb(0x2e4470))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x22252b)))
                    .text_xs()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.folded_tracks.remove(&key);
                        cx.notify();
                    }))
                    .child(div().text_color(t.color).child(t.label.clone()))
                    .child(div().text_color(rgb(0x9ea4b0)).child(t.live_text.clone()))
                    .child(div().text_color(rgb(0x79c0b8)).child("+")),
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
        .w(px(260.0))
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
                .text_color(rgb(0x6e7582))
                .child(if table.is_empty() {
                    "待连接 / 待配置"
                } else {
                    "待启用点位"
                }),
        );
    } else {
        for (i, t) in visible_tracks.iter().enumerate() {
            let key = t.key.clone();
            let disable = t.disable.clone();
            let row_h = label_heights.get(i).copied().unwrap_or(24.0).max(1.0);
            let mut actions = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap_0p5()
                .child(
                    track_icon_btn(
                        ("fold-track", i),
                        ICON_FOLD_SVG,
                        "折叠该轨（收起到折叠栏）",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if visible_count > 1 {
                            this.folded_tracks.insert(key.clone());
                            cx.notify();
                        }
                    })),
                );
            if let Some(action) = disable {
                actions = actions.child(
                    track_icon_btn(
                        ("disable-track", i),
                        ICON_DISABLE_SVG,
                        "不启用该轨（与诊断抽屉点表中取消勾选一致）",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.disable_track(&action, cx);
                    })),
                );
            }
            let row = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .h(px(row_h))
                .min_h(px(0.0))
                .overflow_hidden()
                .items_center()
                .justify_between()
                .gap_1()
                .px_1()
                .rounded_sm()
                .bg(rgb(0x131519))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .child(
                            div()
                                .text_xs()
                                .text_color(t.color)
                                .truncate()
                                .child(t.label.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x9ea4b0))
                                .child(t.live_text.clone()),
                        ),
                )
                .child(actions);
            label_col = label_col.child(row);
        }
    }

    let mut tick_row = div()
        .id("wave-time-axis-ticks")
        .flex()
        .flex_row()
        .flex_1()
        .min_w(px(0.0))
        .items_center()
        .justify_between()
        .px_1()
        .cursor(if wave_dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .on_scroll_wheel(cx.listener(
            move |this, ev: &ScrollWheelEvent, _window, cx| {
                let delta_y = match ev.delta {
                    ScrollDelta::Lines(pt) => pt.y,
                    ScrollDelta::Pixels(pt) => f32::from(pt.y),
                    ScrollDelta::Pages(_) => 0.0,
                };
                if delta_y.abs() < 1e-4 {
                    return;
                }
                let (px_x, px_w, _) = plot_rect_for_axis_wheel.get();
                let cursor_frac = if px_w > 1.0 {
                    ((f32::from(ev.position.x) - px_x) / px_w).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                this.zoom_waveform_at(delta_y > 0.0, cursor_frac, cx);
                cx.stop_propagation();
            },
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                this.wave_dragging = true;
                this.wave_drag_start_x = f32::from(ev.position.x);
                this.wave_drag_start_pan_ms = this.wave_pan_ms;
                this.hover_sample = None;
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _window, cx| {
                if this.wave_dragging {
                    this.wave_dragging = false;
                    cx.notify();
                }
            }),
        );
    for tick_label in axis_ticks {
        tick_row = tick_row.child(
            div()
                .text_xs()
                .text_color(rgb(0x9ea4b0))
                .child(tick_label),
        );
    }

    let time_axis_bar = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .h(px(18.0))
        .pt_0p5()
        .border_t_1()
        .border_color(rgb(0x22252b))
        .child(
            div()
                .w(px(260.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(if hover_ts_str.is_some() {
                    rgb(0x79c0b8)
                } else if eff_pan_ms > 0 {
                    rgb(0xf5d08a)
                } else {
                    rgb(0x6e7582)
                })
                .child(match hover_ts_str {
                    Some(ts) => format!("悬停 {}", ts),
                    None if eff_pan_ms > 0 => {
                        format!("回看 -{:.1}s · 滚轮缩放/左键拖动", eff_pan_ms as f64 / 1000.0)
                    }
                    None => "实时时间轴 · 滚轮缩放/左键拖动".to_string(),
                }),
        )
        .child(tick_row);

    panel
        .child(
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
                        .cursor(if wave_dragging {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                        .on_scroll_wheel(cx.listener(
                            move |this, ev: &ScrollWheelEvent, _window, cx| {
                                let delta_y = match ev.delta {
                                    ScrollDelta::Lines(pt) => pt.y,
                                    ScrollDelta::Pixels(pt) => f32::from(pt.y),
                                    ScrollDelta::Pages(_) => 0.0,
                                };
                                if delta_y.abs() < 1e-4 {
                                    return;
                                }
                                let (px_x, px_w, _) = plot_rect_for_wheel.get();
                                let cursor_frac = if px_w > 1.0 {
                                    ((f32::from(ev.position.x) - px_x) / px_w).clamp(0.0, 1.0)
                                } else {
                                    0.5
                                };
                                this.zoom_waveform_at(delta_y > 0.0, cursor_frac, cx);
                                cx.stop_propagation();
                            },
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                                this.wave_dragging = true;
                                this.wave_drag_start_x = f32::from(ev.position.x);
                                this.wave_drag_start_pan_ms = this.wave_pan_ms;
                                this.hover_sample = None;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _window, cx| {
                                if this.wave_dragging {
                                    this.wave_dragging = false;
                                    cx.notify();
                                }
                            }),
                        )
                        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                            let (px_x, px_w, _) = plot_rect_for_move.get();
                            if px_w <= 1.0 {
                                return;
                            }
                            if this.wave_dragging {
                                if ev.pressed_button != Some(MouseButton::Left) {
                                    this.wave_dragging = false;
                                    cx.notify();
                                    return;
                                }
                                let dx = f32::from(ev.position.x) - this.wave_drag_start_x;
                                let delta_ms = (dx as f64 / px_w as f64) * (period_ms as f64);
                                let max_pan = this.max_wave_pan_ms();
                                let next_pan = (this.wave_drag_start_pan_ms as f64 + delta_ms)
                                    .clamp(0.0, max_pan as f64) as u64;
                                if next_pan != this.wave_pan_ms {
                                    this.wave_pan_ms = next_pan;
                                    this.hover_sample = None;
                                    cx.notify();
                                }
                                return;
                            }
                            if hover_sample_ms.is_empty() {
                                return;
                            }
                            let rel_x = (f32::from(ev.position.x) - px_x).clamp(0.0, px_w);
                            this.hover_sample =
                                find_nearest_sample_at_x(hover_axis, &hover_sample_ms, rel_x, px_w);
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
                                        period_secs,
                                        view_end_ms,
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
        .child(time_axis_bar)
        .into_any_element()
}

/// 空波形状态占位图标（脉冲波形）
const ICON_WAVE_PLACEHOLDER_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12h4l2-7 4 14 2-7h8"/></svg>"##;

/// 空波形状态主体：尚未采集且没有可用轨道时，用居中态替代左右分栏的空壳。
fn render_waveform_empty_body(
    table: &BmsPointTable,
    inspect_summary: String,
    cx: &mut Context<PulseScopeApp>,
) -> impl IntoElement {
    let table_empty = table.is_empty();
    let (title, desc) = if table_empty {
        (
            "尚未配置点位",
            "在顶部导入点表或配置公共点位后，模拟量与阀门时序将绘制在这里。",
        )
    } else {
        (
            "所有分组与模拟量均已关闭",
            "在右上「诊断抽屉 → 点表」中重新启用需要的分组或模拟量，时序轨道会立即出现在这里。",
        )
    };

    let mut body_col = div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(44.0))
                .h(px(44.0))
                .rounded_full()
                .bg(rgb(0x20232a))
                .border_1()
                .border_color(rgb(0x1e2d4a))
                .child(
                    svg()
                        .data(ICON_WAVE_PLACEHOLDER_SVG)
                        .size(px(22.0))
                        .text_color(rgb(0x6e7582)),
                ),
        )
        .child(
            div()
                .text_sm()
                .font_semibold()
                .text_color(rgb(0xd0d4dc))
                .child(title),
        )
        .child(
            div()
                .max_w(px(560.0))
                .text_center()
                .text_xs()
                .text_color(rgb(0x9ea4b0))
                .child(desc),
        );

    if table_empty {
        if !inspect_summary.is_empty() {
            body_col = body_col.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x6e7582))
                    .child(inspect_summary),
            );
        }
    } else {
        body_col = body_col.child(
            dark_btn("wave-open-pt", "打开诊断抽屉", BtnStyle::Primary).on_click(cx.listener(
                |this, _, _, cx| {
                    this.show_drawer = true;
                    this.right_tab = crate::ui::RightTab::PointTable;
                    this.editing_field = None;
                    cx.notify();
                },
            )),
        );
    }

    div()
        .flex()
        .flex_row()
        .items_stretch()
        .flex_1()
        .min_h(px(0.0))
        .rounded_md()
        .bg(rgb(0x090d16))
        .border_1()
        .border_color(rgb(0x20232a))
        .overflow_hidden()
        .px_4()
        .py_3()
        .child(body_col)
}

fn paint_tracks(
    bounds: Bounds<Pixels>,
    frames: &[DecodedFrame],
    table: &BmsPointTable,
    tracks: &[TrackDef],
    period_secs: u64,
    view_end_ms: Option<u64>,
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

    let axis = TimeAxisLayout::from_window(frames, period_secs, view_end_ms);
    let plot_w_f = f32::from(plot_w);
    let heights = track_heights(tracks, frames, f32::from(bounds.size.height));

    let gap = px(4.0);
    let mut cur_y = bounds.origin.y + gap;

    for (ti, t) in tracks.iter().enumerate() {
        let track_h = px(heights[ti]);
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
                    &axis,
                    frames,
                    |f| f.analogs.get(ai).map(|a| a.val as f32).unwrap_or(0.0),
                    min_v,
                    max_v,
                    t.color,
                );
            }
            TrackKind::GlobalCoilOn => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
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
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        let (_, all_off, drop_ch, conf) =
                            eval_global_pair(&table.poppet_coil_on, &table.poppet_coil_off, f);
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if drop_ch > 0 {
                            if drop_ch % 2 == 0 {
                                Some((rgb(0x3b2c14), rgb(0xeab308)))
                            } else {
                                Some((rgb(0x4d3918), rgb(0xf59e0b)))
                            }
                        } else if all_off {
                            Some((rgb(0x22252b), rgb(0x79c0b8)))
                        } else {
                            None
                        }
                    },
                );
            }
            TrackKind::GlobalLimitClose => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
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
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        let (_, all_open, drop_ch, conf) = eval_global_pair(
                            &table.poppet_limit_close,
                            &table.poppet_limit_open,
                            f,
                        );
                        if conf {
                            Some((rgb(0x881337), rgb(0xf43f5e)))
                        } else if drop_ch > 0 {
                            if drop_ch % 2 == 0 {
                                Some((rgb(0x0c3d32), rgb(0x34d399)))
                            } else {
                                Some((rgb(0x114b3d), rgb(0x2dd4bf)))
                            }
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
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.coil_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.coil_on_ch > 0 {
                                if g.coil_on_ch % 2 == 0 {
                                    Some((rgb(0x7c2d12), rgb(0xf97316)))
                                } else {
                                    Some((rgb(0x923516), rgb(0xfb923c)))
                                }
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupCoilOff(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.coil_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.coil_off_dropped_ch > 0 {
                                if g.coil_off_dropped_ch % 2 == 0 {
                                    Some((rgb(0x3b2c14), rgb(0xeab308)))
                                } else {
                                    Some((rgb(0x4d3918), rgb(0xf59e0b)))
                                }
                            } else if g.coil_off_all_high {
                                Some((rgb(0x22252b), rgb(0x79c0b8)))
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupLimitClose(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.limit_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.limit_close_ch > 0 {
                                if g.limit_close_ch % 2 == 0 {
                                    Some((rgb(0x78350f), rgb(0xf59e0b)))
                                } else {
                                    Some((rgb(0x8c3f14), rgb(0xfbbf24)))
                                }
                            } else {
                                None
                            }
                        })
                    },
                );
            }
            TrackKind::GroupLimitOpen(gi) => {
                paint_digital_track(
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
                    |f| {
                        f.groups.get(gi).and_then(|g| {
                            if g.limit_conflict {
                                Some((rgb(0x881337), rgb(0xf43f5e)))
                            } else if g.limit_open_dropped_ch > 0 {
                                if g.limit_open_dropped_ch % 2 == 0 {
                                    Some((rgb(0x0c3d32), rgb(0x34d399)))
                                } else {
                                    Some((rgb(0x114b3d), rgb(0x2dd4bf)))
                                }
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
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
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
                    window, plot_x, cur_y, plot_w, track_h, &axis, frames,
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
                    rgb(0x181a1e),
                ));
                let mut prev_ch = 0u16;
                for (idx, f) in frames.iter().enumerate() {
                    let ch = f.groups.get(gi).map(|g| g.active_ch_num).unwrap_or(0);
                    let (rel_x, raw_w) = axis.sample_px(frames, idx, plot_w_f);
                    let x = plot_x + px(rel_x);
                    let w = px(raw_w + 0.6);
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
                            rgb(0x333740),
                        ));
                    }
                    prev_ch = ch;
                }
            }
            TrackKind::GroupPulse(gi) => {
                window.paint_quad(fill(
                    Bounds::new(point(plot_x, cur_y), size(plot_w, track_h)),
                    rgb(0x181a1e),
                ));
                window.paint_quad(fill(
                    Bounds::new(point(plot_x, cur_y + track_h - px(1.0)), size(plot_w, px(1.0))),
                    rgb(0x22252b),
                ));
                // 柱宽统一为整拍宽度，相邻拍首尾相接（无间隔切换自然连成一片），
                // 只有停顿拍才留空隙；Bitmap 同拍多阀上下叠加，每条阀带高度固定，
                // 总块高随同拍动作阀数线性增长；阀号大的叠在上方、阀号小的在下方；
                // 所有块统一从轨底边对齐向上生长；相邻两个不同阀无停顿连续切换时，
                // 在交界处画一条竖向虚线提示“连续无间隔”。
                let max_sim = pulse_track_max_sim(frames, gi);
                let band_h = px(pulse_band_height(f32::from(track_h), max_sim));
                let mut idx = 0usize;
                let mut prev_end: Option<usize> = None;
                while idx < frames.len() {
                    let vals = frames
                        .get(idx)
                        .and_then(|f| f.groups.get(gi))
                        .map(pulse_vals_of)
                        .unwrap_or_default();
                    if vals.is_empty() {
                        prev_end = None;
                        idx += 1;
                        continue;
                    }
                    let start = idx;
                    while idx < frames.len() {
                        let cur = frames
                            .get(idx)
                            .and_then(|f| f.groups.get(gi))
                            .map(pulse_vals_of)
                            .unwrap_or_default();
                        if cur != vals {
                            break;
                        }
                        if idx > start
                            && is_discontinuous_sample_gap(
                                frames[idx - 1].sample_ms,
                                frames[idx].sample_ms,
                                axis.fallback_step_ms,
                            )
                        {
                            break;
                        }
                        idx += 1;
                    }
                    let end = idx;
                    let mismatch = frames
                        .get(start)
                        .and_then(|f| f.groups.get(gi))
                        .map(|g| g.pulse_mismatch)
                        .unwrap_or(false);
                    let c = if mismatch {
                        rgb(0xf43f5e)
                    } else {
                        rgb(0x79c0b8)
                    };
                    let (rel_x, raw_w) = axis.span_px(frames, start, end, plot_w_f);
                    let x = plot_x + px(rel_x);
                    // 相邻区段 + 0.5px 重叠：无间隙拼接，切换处自然连在一起
                    let run_w = px(raw_w + 0.5).max(px(1.5));
                    let draw_vals = pulse_stack_order(&vals);
                    let n = draw_vals.len();
                    // 块圆角：仅顶部两角圆角，底部贴轨底保持平直
                    let radius = band_h.min(px(4.0));
                    for i in 0..n {
                        let band_top = cur_y + px(pulse_band_top(
                            f32::from(track_h),
                            f32::from(band_h),
                            n,
                            i,
                        ));
                        let mut q = fill(
                            Bounds::new(point(x, band_top), size(run_w, band_h)),
                            c,
                        );
                        if i == 0 {
                            q = q.corner_radii(Corners {
                                top_left: radius,
                                top_right: radius,
                                bottom_right: px(0.0),
                                bottom_left: px(0.0),
                            });
                        }
                        window.paint_quad(q);
                        // 同拍多阀叠加时，在相邻阀带之间画一条细分割线，便于区分各阀
                        if i + 1 < n {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(x, band_top + band_h - px(1.0)),
                                    size(run_w, px(1.0)),
                                ),
                                rgb(0x323741),
                            ));
                        }
                    }
                    // 与上一段首尾相接（中间无停顿拍且采样时间连续）：在交界处画竖向虚线
                    if prev_end == Some(start)
                        && start > 0
                        && !is_discontinuous_sample_gap(
                            frames[start - 1].sample_ms,
                            frames[start].sample_ms,
                            axis.fallback_step_ms,
                        )
                    {
                        let dash = px(3.0);
                        let gap_dash = px(2.0);
                        let line_x = x;
                        let top_y = cur_y + px(3.0);
                        let bottom_y = cur_y + track_h - px(3.0);
                        let mut dy = top_y;
                        while dy < bottom_y {
                            let seg_h = dash.min(bottom_y - dy);
                            window.paint_quad(fill(
                                Bounds::new(point(line_x, dy), size(px(1.0), seg_h)),
                                rgb(0x181a1e),
                            ));
                            dy += dash + gap_dash;
                        }
                    }
                    prev_end = Some(end);
                }
            }
        }
        cur_y += track_h + gap;
    }

    if let Some(h_idx) = hover_sample {
        if h_idx < frames.len() {
            let (rel_x, raw_w) = axis.sample_px(frames, h_idx, plot_w_f);
            let hx = plot_x + px(rel_x + raw_w * 0.5);
            window.paint_quad(fill(
                Bounds::new(point(hx, bounds.origin.y), size(px(1.0), bounds.size.height)),
                rgba(0xe6e8ecaa),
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
    axis: &TimeAxisLayout,
    frames: &[DecodedFrame],
    extract: impl Fn(&DecodedFrame) -> f32,
    min_v: f32,
    max_v: f32,
    color: Rgba,
) {
    window.paint_quad(fill(Bounds::new(point(x0, y0), size(w, h)), rgb(0x181a1e)));
    if frames.len() < 2 {
        return;
    }
    let span = (max_v - min_v).max(1.0);
    let plot_w_f = f32::from(w);
    let mut path = PathBuilder::stroke(px(1.8));
    for (idx, f) in frames.iter().enumerate() {
        let v = extract(f);
        let norm = ((v - min_v) / span).clamp(0.0, 1.0);
        let (rel_x, raw_w) = axis.sample_px(frames, idx, plot_w_f);
        let x = x0 + px(rel_x + raw_w * 0.5);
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
    axis: &TimeAxisLayout,
    frames: &[DecodedFrame],
    state_color: impl Fn(&DecodedFrame) -> Option<(Rgba, Rgba)>,
) {
    window.paint_quad(fill(Bounds::new(point(x0, y0), size(w, h)), rgb(0x181a1e)));
    let plot_w_f = f32::from(w);
    for (idx, f) in frames.iter().enumerate() {
        let (rel_x, raw_w) = axis.sample_px(frames, idx, plot_w_f);
        let x = x0 + px(rel_x);
        let bar_w = px(raw_w + 0.5);
        if let Some((fill_c, top_c)) = state_color(f) {
            window.paint_quad(fill(
                Bounds::new(point(x, y0 + px(3.0)), size(bar_w, h - px(6.0))),
                fill_c,
            ));
            window.paint_quad(fill(
                Bounds::new(point(x, y0 + px(3.0)), size(bar_w, px(2.0))),
                top_c,
            ));
        } else {
            window.paint_quad(fill(
                Bounds::new(
                    point(x, y0 + h - px(3.0)),
                    size(bar_w, px(1.5)),
                ),
                rgb(0x333740),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{pulse_band_height, pulse_band_top, pulse_stack_order};

    #[test]
    fn test_pulse_merge_breaks_across_sample_gap() {
        use super::is_discontinuous_sample_gap;
        // 200ms 正常步长：3 倍以内连续，超过（如断线 8 秒后重连）必须断开合并区段
        assert!(!is_discontinuous_sample_gap(0, 200, 200.0));
        assert!(!is_discontinuous_sample_gap(0, 600, 200.0));
        assert!(is_discontinuous_sample_gap(0, 601, 200.0));
        assert!(is_discontinuous_sample_gap(1_000, 9_000, 200.0));
    }

    #[test]
    fn test_pulse_stack_order_puts_higher_valve_on_top() {
        assert_eq!(pulse_stack_order(&[1, 3, 4]), vec![4, 3, 1]);
        assert_eq!(pulse_stack_order(&[1, 4]), vec![4, 1]);
        assert_eq!(pulse_stack_order(&[2]), vec![2]);
        assert!(pulse_stack_order(&[]).is_empty());
    }

    #[test]
    fn test_pulse_band_height_scales_with_max_simultaneous_valves() {
        let track_h = 50.0f32;
        let h3 = pulse_band_height(track_h, 3);
        let h2 = pulse_band_height(track_h, 2);
        // 单条阀带高度固定，同拍 n 阀叠加总高 = n * band_h，随动作阀数线性增长
        assert!((h3 - 44.0 / 3.0).abs() < 1e-4);
        assert!((h2 - 22.0).abs() < 1e-4);
        assert!(3.0 * h3 > 2.0 * h3);
        assert!(2.0 * h2 > 2.0 * h3);
    }

    #[test]
    fn test_pulse_bands_align_to_track_bottom() {
        let track_h = 50.0f32;
        let band_h = pulse_band_height(track_h, 3);
        // 2 阀块与 3 阀块底边齐平（都贴轨底 3px 内边距），3 阀块向上多出一层
        let top2 = pulse_band_top(track_h, band_h, 2, 0);
        let bottom2 = top2 + 2.0 * band_h;
        let top3 = pulse_band_top(track_h, band_h, 3, 0);
        let bottom3 = top3 + 3.0 * band_h;
        assert!((bottom2 - bottom3).abs() < 1e-4);
        assert!((bottom3 - (track_h - 3.0)).abs() < 1e-4);
        assert!(top3 < top2);
        // 同一块内相邻阀带首尾相接
        let second_top = pulse_band_top(track_h, band_h, 3, 1);
        assert!((second_top - (top3 + band_h)).abs() < 1e-4);
    }

    #[test]
    fn test_realtime_axis_ticks_and_midnight_wrap() {
        let ticks = super::build_realtime_axis_ticks(Some("18:54:50.250"), 60, 5);
        assert_eq!(
            ticks,
            vec!["18:53:50", "18:54:05", "18:54:20", "18:54:35", "18:54:50"]
        );

        let wrapped = super::build_realtime_axis_ticks(Some("00:00:10.000"), 30, 3);
        assert_eq!(wrapped, vec!["23:59:40", "23:59:55", "00:00:10"]);
    }
}
