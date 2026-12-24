use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::Instant;

use chrono::Local;

/// 进程内单调毫秒时钟（用于实时采样，不受系统 NTP 校时回跳影响）
pub fn monotonic_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

use crate::model::{
    AnalogReading, BitBinding, BmsPointTable, ChamberSnapshot, ChamberSource, DecodedFrame,
    GroupSnapshot, GroupSpec, PoppetPolarity, PoppetState, PulseSource, RegisterDesc, RegisterMap,
    ValveSnapshot,
};

pub fn read_bit(regs: &RegisterMap, binding: Option<&BitBinding>) -> bool {
    let Some(b) = binding else {
        return false;
    };
    let word = regs.get(&b.addr).copied().unwrap_or(0);
    let raw = ((word >> b.bit) & 1) == 1;
    if b.polarity_high { raw } else { !raw }
}

fn format_addr_set(addrs: &BTreeSet<u16>) -> String {
    if addrs.is_empty() {
        return "-".into();
    }
    addrs
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join("/")
}

/// 独立判定一对互补布尔信号的状态（active_sig 为动作/闭合侧，rest_sig 为复位/打开侧）
fn eval_pair_state(active_sig: Option<bool>, rest_sig: Option<bool>) -> PoppetState {
    match (active_sig, rest_sig) {
        (Some(true), Some(true)) => PoppetState::Conflict,
        (Some(true), Some(false)) | (Some(true), None) => PoppetState::Closed,
        (Some(false), Some(true)) | (None, Some(true)) => PoppetState::Open,
        (Some(false), Some(false)) => PoppetState::Transition,
        (Some(false), None) => PoppetState::Open,
        (None, Some(false)) => PoppetState::Closed,
        (None, None) => PoppetState::None,
    }
}

/// 配置引导临时探测帧（显式指定采样毫秒与时间戳，供实时采集与回放共用）。
pub fn probe_frame_at(
    regs: &RegisterMap,
    prev_regs: &RegisterMap,
    tick: u64,
    sample_ms: u64,
    timestamp: String,
) -> DecodedFrame {
    DecodedFrame {
        tick,
        is_preview: false,
        sample_ms,
        timestamp,
        running: None,
        registers: regs.clone(),
        prev_registers: prev_regs.clone(),
        reg_descs: Vec::new(),
        analogs: Vec::new(),
        groups: Vec::new(),
        anomalies: Vec::new(),
    }
}

/// 配置引导临时探测帧：尚未应用任何点表时，仅携带原始寄存器快照供向导第 2 步实时显示 DEC/HEX/Bit。
pub fn probe_frame(regs: &RegisterMap, prev_regs: &RegisterMap, tick: u64) -> DecodedFrame {
    let timestamp = Local::now().format("%H:%M:%S%.3f").to_string();
    probe_frame_at(regs, prev_regs, tick, monotonic_now_ms(), timestamp)
}

/// 生成待机预览帧（导入点表后、连接 PLC 前即可直观看到解析出的箱体/阀门/寄存器结构）
pub fn preview_frame(table: &BmsPointTable, view_idx: usize) -> Option<DecodedFrame> {
    if table.is_empty() || table.views.is_empty() {
        return None;
    }
    let empty = RegisterMap::new();
    let mut frame = decode_frame_at(table, view_idx, &empty, &empty, 0, 0, String::new());
    frame.is_preview = true;
    frame.anomalies.clear();
    Some(frame)
}

/// 完全按点表的 `ViewSpec` 与 `GroupSpec` 动态解码 Holding Register 帧（实时便捷封装）
pub fn decode_frame(
    table: &BmsPointTable,
    view_idx: usize,
    regs: &RegisterMap,
    prev_regs: &RegisterMap,
    tick: u64,
) -> DecodedFrame {
    let timestamp = Local::now().format("%H:%M:%S%.3f").to_string();
    decode_frame_at(table, view_idx, regs, prev_regs, tick, monotonic_now_ms(), timestamp)
}

/// 完全按点表的 `ViewSpec` 与 `GroupSpec` 动态解码 Holding Register 帧（显式指定采样毫秒与时间戳）
pub fn decode_frame_at(
    table: &BmsPointTable,
    view_idx: usize,
    regs: &RegisterMap,
    prev_regs: &RegisterMap,
    tick: u64,
    sample_ms: u64,
    timestamp: String,
) -> DecodedFrame {
    let mut reg_desc_map: BTreeMap<u16, RegisterDesc> = BTreeMap::new();
    let mut mark_reg = |addr: u16, label: &str, is_bitmap: bool| {
        reg_desc_map.entry(addr).or_insert_with(|| RegisterDesc {
            addr,
            label: label.to_string(),
            is_bitmap,
        });
    };

    let running = if table.status_bits.is_empty() {
        None
    } else {
        for sb in &table.status_bits {
            mark_reg(sb.addr, "除尘器运行状态", true);
        }
        Some(table.status_bits.iter().any(|b| read_bit(regs, Some(b))))
    };

    let mut analogs = Vec::new();
    let mut anomalies = Vec::new();

    for a in &table.analogs {
        if !table.enabled_analogs.contains(&a.addr) {
            continue;
        }
        let val = regs.get(&a.addr).copied().unwrap_or(0);
        mark_reg(a.addr, &a.name, false);
        analogs.push(AnalogReading {
            name: a.name.clone(),
            addr: a.addr,
            val,
        });
    }

    let mut groups = Vec::new();
    if let Some(view) = table.views.get(view_idx).or_else(|| table.views.first()) {
        for spec in &view.groups {
            // 每路分组自带极性（向导/点表生成时已写入），不再回退读全局 table.poppet_polarity，
            // 否则多路离线混合极性时默认极性的路会被第 1 路的反向极性静默覆盖。
            groups.push(decode_group(
                spec,
                spec.poppet_polarity,
                regs,
                &mut mark_reg,
                &mut anomalies,
            ));
        }
    }

    DecodedFrame {
        tick,
        is_preview: false,
        sample_ms,
        timestamp,
        running,
        registers: regs.clone(),
        prev_registers: prev_regs.clone(),
        reg_descs: reg_desc_map.into_values().collect(),
        analogs,
        groups,
        anomalies,
    }
}

fn decode_group(
    spec: &GroupSpec,
    poppet_polarity: PoppetPolarity,
    regs: &RegisterMap,
    mark_reg: &mut impl FnMut(u16, &str, bool),
    anomalies: &mut Vec<String>,
) -> GroupSnapshot {
    let n = spec.chamber_count.max(1);
    let m = spec.valve_count;

    // 解析脉冲阀地址集合与激活阀门
    let mut pulse_addrs = BTreeSet::new();
    let pulse_is_bitmap = matches!(
        spec.pulse_source,
        PulseSource::SharedBitmap(_) | PulseSource::MatrixBitmap(_)
    );
    match &spec.pulse_source {
        PulseSource::SharedBitmap(map) => {
            for b in map.values() {
                pulse_addrs.insert(b.addr);
                mark_reg(b.addr, &format!("{} · 脉冲阀(Bitmap)", spec.name), true);
            }
        }
        PulseSource::SharedIndex(idx) => {
            pulse_addrs.insert(idx.addr);
            mark_reg(idx.addr, &format!("{} · 脉冲阀号", spec.name), false);
        }
        PulseSource::MatrixBitmap(map) => {
            for b in map.values() {
                pulse_addrs.insert(b.addr);
                mark_reg(b.addr, &format!("{} · 脉冲阀矩阵", spec.name), true);
            }
        }
        PulseSource::None => {}
    }

    let shared_active_valves: Vec<u16> = match &spec.pulse_source {
        PulseSource::SharedBitmap(map) => (1..=m)
            .filter(|v| read_bit(regs, map.get(v)))
            .collect(),
        PulseSource::SharedIndex(idx) => {
            let v = regs.get(&idx.addr).copied().unwrap_or(0);
            if v >= idx.base && v <= m {
                vec![v]
            } else {
                vec![]
            }
        }
        _ => vec![],
    };

    match &spec.chamber_source {
        ChamberSource::PoppetBitmap {
            coil_on,
            coil_off,
            limit_open,
            limit_close,
            cmd_down,
            cmd_up,
        } => {
            let mut poppet_addrs = BTreeSet::new();
            for b in coil_on.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 得电(线圈)", true);
            }
            for b in coil_off.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 失电(线圈)", true);
            }
            for b in limit_open.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 开到位(限位)", true);
            }
            for b in limit_close.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 关到位(限位)", true);
            }
            for b in cmd_down.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 下压动作", true);
            }
            for b in cmd_up.values() {
                poppet_addrs.insert(b.addr);
                mark_reg(b.addr, "提升阀 · 上拉动作", true);
            }

            let has_coil_on = !coil_on.is_empty();
            let has_coil_off = !coil_off.is_empty();
            let has_limit_open = !limit_open.is_empty();
            let has_limit_close = !limit_close.is_empty();
            let has_cmd_down = !cmd_down.is_empty();
            let has_cmd_up = !cmd_up.is_empty();
            let has_coil = has_coil_on || has_coil_off;
            let has_limit = has_limit_open || has_limit_close;

            let mut chambers = Vec::with_capacity(n as usize);
            let mut down_chambers = Vec::new();
            let mut coil_on_chambers = Vec::new();
            let mut coil_off_dropped = Vec::new();
            let mut limit_close_chambers = Vec::new();
            let mut limit_open_dropped = Vec::new();
            let mut cmd_down_ch = 0;
            let mut cmd_up_ch = 0;
            let mut coil_conflict = false;
            let mut limit_conflict = false;

            for c in 1..=n {
                let c_on = has_coil_on.then(|| read_bit(regs, coil_on.get(&c)));
                let c_off = has_coil_off.then(|| read_bit(regs, coil_off.get(&c)));
                let l_open = has_limit_open.then(|| read_bit(regs, limit_open.get(&c)));
                let l_close = has_limit_close.then(|| read_bit(regs, limit_close.get(&c)));
                let cd = has_cmd_down.then(|| read_bit(regs, cmd_down.get(&c)));
                let cu = has_cmd_up.then(|| read_bit(regs, cmd_up.get(&c)));

                if c_on == Some(true) {
                    coil_on_chambers.push(c);
                }
                if c_off == Some(false) {
                    coil_off_dropped.push(c);
                }
                if l_close == Some(true) {
                    limit_close_chambers.push(c);
                }
                if l_open == Some(false) {
                    limit_open_dropped.push(c);
                }
                if cd == Some(true) && cmd_down_ch == 0 {
                    cmd_down_ch = c;
                }
                if cu == Some(true) && cmd_up_ch == 0 {
                    cmd_up_ch = c;
                }

                let coil_state = match poppet_polarity {
                    PoppetPolarity::EnergizeToClose => eval_pair_state(c_on, c_off),
                    PoppetPolarity::EnergizeToOpen => eval_pair_state(c_off, c_on),
                };
                if coil_state == PoppetState::Conflict {
                    coil_conflict = true;
                    anomalies.push(format!("{} {}#箱 得电与失电同时为1 (线圈冲突)", spec.name, c));
                }

                let limit_state = eval_pair_state(l_close, l_open);
                if limit_state == PoppetState::Conflict {
                    limit_conflict = true;
                    anomalies.push(format!("{} {}#箱 开到位与关到位同时为1 (限位冲突)", spec.name, c));
                }

                // 动作信号（线圈）与状态信号（限位）独立判定，仅当两者均处于稳态且相反时标记不一致
                let action_limit_mismatch = has_coil
                    && has_limit
                    && matches!(coil_state, PoppetState::Open | PoppetState::Closed)
                    && matches!(limit_state, PoppetState::Open | PoppetState::Closed)
                    && coil_state != limit_state;

                // 主状态：冲突上浮；否则存在限位反馈时取限位，无时取动作线圈状态
                let poppet_state = if coil_state == PoppetState::Conflict
                    || limit_state == PoppetState::Conflict
                {
                    PoppetState::Conflict
                } else if has_limit {
                    limit_state
                } else if has_coil {
                    coil_state
                } else if cd == Some(true) {
                    PoppetState::Closed
                } else {
                    PoppetState::Open
                };

                if poppet_state == PoppetState::Closed {
                    down_chambers.push(c);
                }

                chambers.push(ChamberSnapshot {
                    num: c,
                    poppet_state,
                    coil_state,
                    coil_on: c_on,
                    coil_off: c_off,
                    limit_state,
                    limit_open: l_open,
                    limit_close: l_close,
                    action_limit_mismatch,
                    cmd_down: cd,
                    cmd_up: cu,
                    active_online: false,
                    valves: (1..=m)
                        .map(|v| ValveSnapshot {
                            num: v,
                            firing: false,
                            mismatch: false,
                        })
                        .collect(),
                });
            }

            let has_conflict = coil_conflict || limit_conflict;

            if down_chambers.len() > 1 {
                let kind_lbl = if has_limit { "关到位" } else { "得电" };
                anomalies.push(format!(
                    "{} 检测到 {} 个箱体同时{}离线 ({:?})",
                    spec.name,
                    down_chambers.len(),
                    kind_lbl,
                    down_chambers
                ));
            }

            let mut active_pulse_val = 0;
            let mut active_pulse_vals: Vec<u16> = Vec::new();
            let mut pulse_mismatch = false;

            if let PulseSource::MatrixBitmap(map) = &spec.pulse_source {
                for ch in &mut chambers {
                    for vl in &mut ch.valves {
                        if read_bit(regs, map.get(&(ch.num, vl.num))) {
                            vl.firing = true;
                            if !active_pulse_vals.contains(&vl.num) {
                                active_pulse_vals.push(vl.num);
                            }
                            if active_pulse_val == 0 {
                                active_pulse_val = vl.num;
                            }
                            if ch.poppet_state != PoppetState::Closed {
                                vl.mismatch = true;
                                pulse_mismatch = true;
                            }
                        }
                    }
                }
            } else if !shared_active_valves.is_empty() && down_chambers.is_empty() {
                active_pulse_vals = shared_active_valves.clone();
                active_pulse_val = shared_active_valves[0];
                pulse_mismatch = true;
                let expect_lbl = if has_limit { "关到位" } else { "得电" };
                let labels = shared_active_valves
                    .iter()
                    .map(|v| format!("V{}", v))
                    .collect::<Vec<_>>()
                    .join("+");
                anomalies.push(format!(
                    "{} 脉冲阀 {} 动作，但无提升阀处于{}态",
                    spec.name, labels, expect_lbl
                ));
            } else {
                active_pulse_vals = shared_active_valves.clone();
                for &c in &down_chambers {
                    for &v in &shared_active_valves {
                        if let Some(ch) = chambers.get_mut((c - 1) as usize) {
                            if let Some(vl) = ch.valves.get_mut((v - 1) as usize) {
                                vl.firing = true;
                                if active_pulse_val == 0 {
                                    active_pulse_val = v;
                                }
                            }
                        }
                    }
                }
            }
            active_pulse_vals.sort_unstable();
            active_pulse_vals.dedup();

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: true,
                pulse_is_bitmap,
                mismatch_timeout_ms: spec.mismatch_timeout_ms,
                poppet_addr_label: format_addr_set(&poppet_addrs),
                pulse_addr_label: format_addr_set(&pulse_addrs),
                has_coil_on,
                has_coil_off,
                has_limit_open,
                has_limit_close,
                has_cmd_down,
                has_cmd_up,
                chambers,
                active_ch_num: down_chambers.first().copied().unwrap_or(0),
                active_ch_nums: down_chambers,
                coil_on_ch: coil_on_chambers.first().copied().unwrap_or(0),
                coil_off_all_high: coil_off_dropped.is_empty(),
                coil_off_dropped_ch: coil_off_dropped.first().copied().unwrap_or(0),
                coil_conflict,
                limit_close_ch: limit_close_chambers.first().copied().unwrap_or(0),
                limit_open_all_high: limit_open_dropped.is_empty(),
                limit_open_dropped_ch: limit_open_dropped.first().copied().unwrap_or(0),
                limit_conflict,
                cmd_down_ch,
                cmd_up_ch,
                has_conflict,
                active_pulse_val,
                active_pulse_vals,
                pulse_mismatch,
            }
        }
        ChamberSource::OnlineBitmap(map) => {
            let mut ch_addrs = BTreeSet::new();
            for b in map.values() {
                ch_addrs.insert(b.addr);
                mark_reg(b.addr, &format!("{} · 箱体(Bitmap)", spec.name), true);
            }

            let mut active_ch_nums: Vec<u16> = Vec::new();
            let mut active_pulse_val = 0;
            let mut active_pulse_vals: Vec<u16> = Vec::new();
            let mut chambers = Vec::with_capacity(n as usize);

            for c in 1..=n {
                let is_act = read_bit(regs, map.get(&c));
                if is_act {
                    active_ch_nums.push(c);
                }
                let valves = (1..=m)
                    .map(|v| {
                        let firing = match &spec.pulse_source {
                            PulseSource::MatrixBitmap(pm) => read_bit(regs, pm.get(&(c, v))),
                            _ => is_act && shared_active_valves.contains(&v),
                        };
                        if firing {
                            if !active_pulse_vals.contains(&v) {
                                active_pulse_vals.push(v);
                            }
                            if active_pulse_val == 0 {
                                active_pulse_val = v;
                            }
                        }
                        ValveSnapshot {
                            num: v,
                            firing,
                            mismatch: false,
                        }
                    })
                    .collect();

                chambers.push(ChamberSnapshot {
                    num: c,
                    poppet_state: PoppetState::None,
                    coil_state: PoppetState::None,
                    coil_on: None,
                    coil_off: None,
                    limit_state: PoppetState::None,
                    limit_open: None,
                    limit_close: None,
                    action_limit_mismatch: false,
                    cmd_down: None,
                    cmd_up: None,
                    active_online: is_act,
                    valves,
                });
            }
            let active_ch_num = active_ch_nums.first().copied().unwrap_or(0);
            // 共用脉冲阀（Bitmap / 序号）直接按实际信号取值，不依赖箱体是否在动作态
            if !matches!(spec.pulse_source, PulseSource::MatrixBitmap(_)) {
                active_pulse_vals = shared_active_valves.clone();
                active_pulse_val = active_pulse_vals.first().copied().unwrap_or(0);
            }

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: false,
                pulse_is_bitmap,
                mismatch_timeout_ms: spec.mismatch_timeout_ms,
                poppet_addr_label: format_addr_set(&ch_addrs),
                pulse_addr_label: format_addr_set(&pulse_addrs),
                has_coil_on: false,
                has_coil_off: false,
                has_limit_open: false,
                has_limit_close: false,
                has_cmd_down: false,
                has_cmd_up: false,
                chambers,
                active_ch_num,
                active_ch_nums,
                coil_on_ch: 0,
                coil_off_all_high: true,
                coil_off_dropped_ch: 0,
                coil_conflict: false,
                limit_close_ch: 0,
                limit_open_all_high: true,
                limit_open_dropped_ch: 0,
                limit_conflict: false,
                cmd_down_ch: 0,
                cmd_up_ch: 0,
                has_conflict: false,
                active_pulse_val,
                active_pulse_vals,
                pulse_mismatch: false,
            }
        }
        ChamberSource::OnlineIndex(cb) => {
            mark_reg(cb.addr, &format!("{} · 箱体号", spec.name), false);
            let active_ch = regs.get(&cb.addr).copied().unwrap_or(0);
            let mut active_pulse_val = 0;
            let mut active_pulse_vals: Vec<u16> = Vec::new();
            let mut chambers = Vec::with_capacity(n as usize);

            for c in 1..=n {
                let is_act = c == active_ch;
                let valves = (1..=m)
                    .map(|v| {
                        let firing = is_act && shared_active_valves.contains(&v);
                        ValveSnapshot {
                            num: v,
                            firing,
                            mismatch: false,
                        }
                    })
                    .collect();
                chambers.push(ChamberSnapshot {
                    num: c,
                    poppet_state: PoppetState::None,
                    coil_state: PoppetState::None,
                    coil_on: None,
                    coil_off: None,
                    limit_state: PoppetState::None,
                    limit_open: None,
                    limit_close: None,
                    action_limit_mismatch: false,
                    cmd_down: None,
                    cmd_up: None,
                    active_online: is_act,
                    valves,
                });
            }
            let active_ch_nums = if active_ch >= cb.base && active_ch <= n {
                vec![active_ch]
            } else {
                vec![]
            };
            // 序号脉冲阀（1-2-3-4-5 / 1-0-2-0...）直接按实际寄存器值取值，不依赖箱体号是否同时在动作
            if !matches!(spec.pulse_source, PulseSource::MatrixBitmap(_)) {
                active_pulse_vals = shared_active_valves.clone();
                active_pulse_val = active_pulse_vals.first().copied().unwrap_or(0);
            }

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: false,
                pulse_is_bitmap,
                mismatch_timeout_ms: spec.mismatch_timeout_ms,
                poppet_addr_label: cb.addr.to_string(),
                pulse_addr_label: format_addr_set(&pulse_addrs),
                has_coil_on: false,
                has_coil_off: false,
                has_limit_open: false,
                has_limit_close: false,
                has_cmd_down: false,
                has_cmd_up: false,
                chambers,
                active_ch_num: active_ch,
                active_ch_nums,
                coil_on_ch: 0,
                coil_off_all_high: true,
                coil_off_dropped_ch: 0,
                coil_conflict: false,
                limit_close_ch: 0,
                limit_open_all_high: true,
                limit_open_dropped_ch: 0,
                limit_conflict: false,
                cmd_down_ch: 0,
                cmd_up_ch: 0,
                has_conflict: false,
                active_pulse_val,
                active_pulse_vals,
                pulse_mismatch: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::excel::parse_bms_matrix;
    use crate::model::RegisterMap;

    fn table_with_index_pulse() -> BmsPointTable {
        let rows = vec![
            vec!["箱体号A（1～2）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀A号（1～5）".into(), "Int".into(), "40015".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "index.xlsx".into()).unwrap();
        tbl.set_group_enabled("index-a", true);
        tbl
    }

    fn table_with_poppet_and_bitmap_pulse() -> BmsPointTable {
        let rows = vec![
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
            vec!["脉冲阀 1".into(), "Bool".into(), "40028:0".into(), "".into()],
            vec!["脉冲阀 2".into(), "Bool".into(), "40028:1".into(), "".into()],
            vec!["脉冲阀 3".into(), "Bool".into(), "40028:2".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "bitmap.xlsx".into()).unwrap();
        tbl.set_group_enabled("poppet", true);
        tbl
    }

    fn decode_one(table: &BmsPointTable, regs: &RegisterMap) -> GroupSnapshot {
        let f = decode_frame(table, 0, regs, regs, 1);
        assert_eq!(f.groups.len(), 1);
        f.groups[0].clone()
    }

    #[test]
    fn test_index_pulse_continuous_and_with_pause() {
        let table = table_with_index_pulse();
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1);
        // 情况1: 1-2-3-4-5 中间不停顿
        for v in 1..=5u16 {
            regs.insert(40015, v);
            let g = decode_one(&table, &regs);
            assert_eq!(g.active_pulse_val, v);
            assert_eq!(g.active_pulse_vals, vec![v]);
        }
        // 情况2: 1-0-2-0-3-0-4-0-5
        for (v, expect) in [(1, vec![1]), (0, vec![]), (2, vec![2]), (0, vec![]), (5, vec![5])] {
            regs.insert(40015, v);
            let g = decode_one(&table, &regs);
            assert_eq!(g.active_pulse_val, v);
            assert_eq!(g.active_pulse_vals, expect);
        }
    }

    #[test]
    fn test_index_pulse_visible_without_chamber_index() {
        let table = table_with_index_pulse();
        let mut regs = RegisterMap::new();
        regs.insert(40009, 0); // 箱体号未给出
        regs.insert(40015, 3);
        let g = decode_one(&table, &regs);
        assert_eq!(g.active_pulse_val, 3, "脉冲阀号必须按实际寄存器值显示");
        assert_eq!(g.active_pulse_vals, vec![3]);
    }

    #[test]
    fn test_bitmap_pulse_continuous_pause_and_multi_bits() {
        let table = table_with_poppet_and_bitmap_pulse();
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1); // 1#箱得电
        regs.insert(40021, 0);
        // Bitmap 单步无停顿：1 -> 2 -> 3
        for v in 1..=3u16 {
            regs.insert(40028, 1u16 << (v - 1));
            let g = decode_one(&table, &regs);
            assert_eq!(g.active_pulse_val, v);
            assert_eq!(g.active_pulse_vals, vec![v]);
        }
        // Bitmap 有停顿：拍 0 无置位
        regs.insert(40028, 0);
        let g = decode_one(&table, &regs);
        assert!(g.active_pulse_vals.is_empty());
        // 同一拍多位为 1：两个阀都要保留
        regs.insert(40028, 0b101);
        let g = decode_one(&table, &regs);
        assert_eq!(g.active_pulse_vals, vec![1, 3]);
    }

    #[test]
    fn test_index_chamber_falls_back_to_bitmap_pulse() {
        // 点表只有箱体号 A + 脉冲阀 Bitmap（无提升阀、无序号脉冲阀）：
        // A 列箱体分组也必须直接展示 Bitmap 脉冲阀实际信号
        let rows = vec![
            vec!["箱体号A（1～2）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀 1".into(), "Bool".into(), "40028:0".into(), "".into()],
            vec!["脉冲阀 2".into(), "Bool".into(), "40028:1".into(), "".into()],
            vec!["脉冲阀 3".into(), "Bool".into(), "40028:2".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "ch_a_bitmap.xlsx".into()).unwrap();
        tbl.set_group_enabled("index-a", true);
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1); // 1#箱在线
        regs.insert(40028, 0b010); // 2#脉冲阀置位
        let g = decode_one(&tbl, &regs);
        assert_eq!(g.active_pulse_val, 2);
        assert_eq!(g.active_pulse_vals, vec![2]);
        assert!(g.chambers[0].valves[1].firing);
    }

    #[test]
    fn test_poppet_reverse_polarity_energize_to_open() {
        let mut table = table_with_poppet_and_bitmap_pulse();
        // 极性为每路分组自带属性（不再回退读 table.poppet_polarity）
        for v in &mut table.views {
            for g in &mut v.groups {
                g.poppet_polarity = PoppetPolarity::EnergizeToOpen;
            }
        }
        let mut regs = RegisterMap::new();
        // 反向极性：得电(40020:0)=1、失电(40021:0)=0 => 打开(Open)
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        let g = decode_one(&table, &regs);
        assert_eq!(g.chambers[0].coil_state, PoppetState::Open);
        assert_eq!(g.active_ch_num, 0);

        // 反向极性：得电(40020:0)=0、失电(40021:0)=1 => 关闭离线(Closed)
        regs.insert(40020, 0);
        regs.insert(40021, 1);
        let g = decode_one(&table, &regs);
        assert_eq!(g.chambers[0].coil_state, PoppetState::Closed);
        assert_eq!(g.active_ch_num, 1);
        assert_eq!(g.active_ch_nums, vec![1]);
    }

    #[test]
    fn test_poppet_action_and_limit_mismatch_flagged() {
        let rows = vec![
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
            vec!["提升阀1开到位".into(), "Bool".into(), "40022:0".into(), "".into()],
            vec!["提升阀1关到位".into(), "Bool".into(), "40023:0".into(), "".into()],
        ];
        let mut table = parse_bms_matrix(&rows, "dual.xlsx".into()).unwrap();
        table.set_group_enabled("poppet", true);
        let mut regs = RegisterMap::new();
        // 动作：得电(Closed)，但限位仍为开到位(Open) => 两者独立保留并标记不一致
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        regs.insert(40022, 1);
        regs.insert(40023, 0);
        let g = decode_one(&table, &regs);
        assert_eq!(g.chambers[0].coil_state, PoppetState::Closed);
        assert_eq!(g.chambers[0].limit_state, PoppetState::Open);
        assert!(g.chambers[0].action_limit_mismatch);
    }

    #[test]
    fn test_online_bitmap_preserves_multiple_active_chambers() {
        let rows = vec![
            vec!["左岸箱体号 1".into(), "Bool".into(), "40032:0".into(), "".into()],
            vec!["左岸箱体号 2".into(), "Bool".into(), "40032:1".into(), "".into()],
            vec!["左岸箱体号 3".into(), "Bool".into(), "40032:2".into(), "".into()],
        ];
        let mut table = parse_bms_matrix(&rows, "left.xlsx".into()).unwrap();
        table.set_group_enabled("left", true);
        let mut regs = RegisterMap::new();
        regs.insert(40032, 0b101); // 1# 与 3# 同时置位
        let g = decode_one(&table, &regs);
        assert_eq!(g.active_ch_num, 1);
        assert_eq!(g.active_ch_nums, vec![1, 3]);
    }
}

