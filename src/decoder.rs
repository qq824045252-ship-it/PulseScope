use std::collections::{BTreeMap, BTreeSet};

use chrono::Local;

use crate::model::{
    AnalogReading, BitBinding, BmsPointTable, ChamberSnapshot, ChamberSource, DecodedFrame,
    GroupSnapshot, GroupSpec, PoppetState, PulseSource, RegisterDesc, RegisterMap, ValveSnapshot,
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

/// 生成待机预览帧（导入点表后、连接 PLC 前即可直观看到解析出的箱体/阀门/寄存器结构）
pub fn preview_frame(table: &BmsPointTable, view_idx: usize) -> Option<DecodedFrame> {
    if table.is_empty() || table.views.is_empty() {
        return None;
    }
    let empty = RegisterMap::new();
    let mut frame = decode_frame(table, view_idx, &empty, &empty, 0);
    frame.is_preview = true;
    frame.anomalies.clear();
    Some(frame)
}

/// 完全按点表的 `ViewSpec` 与 `GroupSpec` 动态解码 Holding Register 帧
pub fn decode_frame(
    table: &BmsPointTable,
    view_idx: usize,
    regs: &RegisterMap,
    prev_regs: &RegisterMap,
    tick: u64,
) -> DecodedFrame {
    let timestamp = Local::now().format("%H:%M:%S%.3f").to_string();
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
            groups.push(decode_group(spec, regs, &mut mark_reg, &mut anomalies));
        }
    }

    DecodedFrame {
        tick,
        is_preview: false,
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

                let coil_state = eval_pair_state(c_on, c_off);
                if coil_state == PoppetState::Conflict {
                    coil_conflict = true;
                    anomalies.push(format!("{} {}#箱 得电与失电同时为1 (线圈冲突)", spec.name, c));
                }

                let limit_state = eval_pair_state(l_close, l_open);
                if limit_state == PoppetState::Conflict {
                    limit_conflict = true;
                    anomalies.push(format!("{} {}#箱 开到位与关到位同时为1 (限位冲突)", spec.name, c));
                }

                // 主状态：存在限位时优先取限位反馈，否则取线圈状态；任一冲突均上浮为 Conflict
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
            let mut pulse_mismatch = false;

            if let PulseSource::MatrixBitmap(map) = &spec.pulse_source {
                for ch in &mut chambers {
                    for vl in &mut ch.valves {
                        if read_bit(regs, map.get(&(ch.num, vl.num))) {
                            vl.firing = true;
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
                active_pulse_val = shared_active_valves[0];
                pulse_mismatch = true;
                let expect_lbl = if has_limit { "关到位" } else { "得电" };
                anomalies.push(format!(
                    "{} 脉冲阀 V{} 动作，但无提升阀处于{}态",
                    spec.name, active_pulse_val, expect_lbl
                ));
            } else {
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

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: true,
                pulse_is_bitmap,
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
                pulse_mismatch,
            }
        }
        ChamberSource::OnlineBitmap(map) => {
            let mut ch_addrs = BTreeSet::new();
            for b in map.values() {
                ch_addrs.insert(b.addr);
                mark_reg(b.addr, &format!("{} · 箱体(Bitmap)", spec.name), true);
            }

            let mut active_ch_num = 0;
            let mut active_pulse_val = 0;
            let mut chambers = Vec::with_capacity(n as usize);

            for c in 1..=n {
                let is_act = read_bit(regs, map.get(&c));
                if is_act && active_ch_num == 0 {
                    active_ch_num = c;
                }
                let valves = (1..=m)
                    .map(|v| {
                        let firing = match &spec.pulse_source {
                            PulseSource::MatrixBitmap(pm) => read_bit(regs, pm.get(&(c, v))),
                            _ => is_act && shared_active_valves.contains(&v),
                        };
                        if firing && active_pulse_val == 0 {
                            active_pulse_val = v;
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
                    cmd_down: None,
                    cmd_up: None,
                    active_online: is_act,
                    valves,
                });
            }

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: false,
                pulse_is_bitmap,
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
                pulse_mismatch: false,
            }
        }
        ChamberSource::OnlineIndex(cb) => {
            mark_reg(cb.addr, &format!("{} · 箱体号", spec.name), false);
            let active_ch = regs.get(&cb.addr).copied().unwrap_or(0);
            let mut active_pulse_val = 0;
            let mut chambers = Vec::with_capacity(n as usize);

            for c in 1..=n {
                let is_act = c == active_ch;
                let valves = (1..=m)
                    .map(|v| {
                        let firing = is_act && shared_active_valves.contains(&v);
                        if firing && active_pulse_val == 0 {
                            active_pulse_val = v;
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
                    cmd_down: None,
                    cmd_up: None,
                    active_online: is_act,
                    valves,
                });
            }

            GroupSnapshot {
                name: spec.name.clone(),
                is_offline: false,
                pulse_is_bitmap,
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
                pulse_mismatch: false,
            }
        }
    }
}
