use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{BmsPointTable, ChangeEvent, DecodedFrame, EventKind, PoppetState};

/// 100% 数据驱动的实时清灰时序统计：
/// 1. 脉冲阀实际喷吹间隔（相邻喷吹上升沿间隔 + 均值 + 脉宽，序号/Bitmap、有无停顿统一）
/// 2. 单箱喷吹周期（提升阀下压喷吹到抬升复位）
/// 3. 提升阀到下一个提升阀抬升间隔
/// 4. 所有箱体轮询喷吹一遍的完整周期
#[derive(Debug, Clone)]
pub struct TimingStats {
    pub active_group_key: String,
    pub total_chambers: usize,

    /// 每个分组最近一次脉冲阀上升沿采样时刻（ms，用于计算相邻喷吹间隔）
    pulse_last_edge_at: BTreeMap<usize, u64>,
    /// (分组序号, 阀号) → 本阀上升沿采样时刻（ms，逐阀独立计算脉宽）
    pulse_active: BTreeMap<(usize, u16), u64>,
    pub pulse_interval_ms: Option<u64>,
    pub last_pulse_width_ms: Option<u64>,
    pulse_intervals: VecDeque<u64>,
    pulse_widths: VecDeque<u64>,
    /// 最近一次脉冲阀下降沿时刻（用于计算离线清灰 末喷→抬升沉降时间）
    last_pulse_end_at: Option<u64>,
    /// 离线清灰：提升阀关阀开始 → 本箱首阀喷吹上升沿延时
    pub pre_pulse_delay_ms: Option<u64>,
    /// 离线清灰：本箱末阀喷吹结束 → 提升阀抬升复位沉降时间
    pub post_pulse_settle_ms: Option<u64>,
    /// 当前离线箱是否已记录首喷延时
    chamber_first_pulse_recorded: BTreeSet<u16>,

    prev_poppet_states: BTreeMap<u16, PoppetState>,
    prev_online_states: BTreeMap<u16, bool>,
    chamber_down_starts: BTreeMap<u16, u64>,
    active_chamber_start: Option<(u16, u64)>,
    pub chamber_cycle_ms: Option<u64>,
    pub last_completed_chamber: Option<u16>,
    chamber_cycles: VecDeque<u64>,

    last_poppet_lift: Option<(u16, u64)>,
    pub poppet_lift_interval_ms: Option<u64>,
    pub poppet_lift_pair: String,

    round_start_at: Option<u64>,
    pub round_completed: BTreeSet<u16>,
    pub full_round_cycle_ms: Option<u64>,
    pub completed_rounds: u32,
}

impl Default for TimingStats {
    fn default() -> Self {
        Self {
            active_group_key: String::new(),
            total_chambers: 0,
            pulse_last_edge_at: BTreeMap::new(),
            pulse_active: BTreeMap::new(),
            pulse_interval_ms: None,
            last_pulse_width_ms: None,
            pulse_intervals: VecDeque::with_capacity(32),
            pulse_widths: VecDeque::with_capacity(32),
            last_pulse_end_at: None,
            pre_pulse_delay_ms: None,
            post_pulse_settle_ms: None,
            chamber_first_pulse_recorded: BTreeSet::new(),
            prev_poppet_states: BTreeMap::new(),
            prev_online_states: BTreeMap::new(),
            chamber_down_starts: BTreeMap::new(),
            active_chamber_start: None,
            chamber_cycle_ms: None,
            last_completed_chamber: None,
            chamber_cycles: VecDeque::with_capacity(24),
            last_poppet_lift: None,
            poppet_lift_interval_ms: None,
            poppet_lift_pair: String::new(),
            round_start_at: None,
            round_completed: BTreeSet::new(),
            full_round_cycle_ms: None,
            completed_rounds: 0,
        }
    }
}

impl TimingStats {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn avg_pulse_interval_ms(&self) -> Option<u64> {
        if self.pulse_intervals.is_empty() {
            return None;
        }
        let sum: u64 = self.pulse_intervals.iter().copied().sum();
        Some(sum / self.pulse_intervals.len() as u64)
    }

    pub fn avg_pulse_width_ms(&self) -> Option<u64> {
        if self.pulse_widths.is_empty() {
            return None;
        }
        let sum: u64 = self.pulse_widths.iter().copied().sum();
        Some(sum / self.pulse_widths.len() as u64)
    }

    pub fn avg_chamber_cycle_ms(&self) -> Option<u64> {
        if self.chamber_cycles.is_empty() {
            return None;
        }
        let sum: u64 = self.chamber_cycles.iter().copied().sum();
        Some(sum / self.chamber_cycles.len() as u64)
    }

    pub fn live_chamber_elapsed(&self, now_ms: u64) -> Option<(u16, u64)> {
        self.active_chamber_start
            .map(|(ch, st)| (ch, now_ms.saturating_sub(st)))
    }

    pub fn estimated_full_round_ms(&self) -> Option<u64> {
        if self.full_round_cycle_ms.is_some() {
            return self.full_round_cycle_ms;
        }
        if self.total_chambers > 0 {
            self.poppet_lift_interval_ms
                .map(|iv| iv.saturating_mul(self.total_chambers as u64))
        } else {
            None
        }
    }

    /// 按当前拍全部脉冲阀的 firing 位独立观察时序，不依赖“同箱”或“0 作停顿”假设：
    /// - 序号 1-2-3-4-5 连续无停顿：每个新阀上升沿结算上一阀脉宽，并记录相邻喷吹间隔
    /// - 序号 1-0-2-0-3：0 拍自然结算脉宽，下一阀上升沿记录含停顿的真实间隔
    /// - Bitmap 单/多位、连续或停顿：逐位置位/复位独立计算
    fn active_vals_of(group: &crate::model::GroupSnapshot) -> BTreeSet<u16> {
        if !group.active_pulse_vals.is_empty() {
            return group.active_pulse_vals.iter().copied().collect();
        }
        let mut set = BTreeSet::new();
        for ch in &group.chambers {
            for vl in &ch.valves {
                if vl.firing {
                    set.insert(vl.num);
                }
            }
        }
        set
    }

    /// 仅针对单个分组（一路）进行独立脉冲与箱体时序统计，避免多路并行时互相覆盖。
    pub fn observe_group(&mut self, now_ms: u64, group: &crate::model::GroupSnapshot) {
        let key = format!("{}#{}", group.name, group.chambers.len());
        if self.active_group_key != key {
            self.reset();
            self.active_group_key = key;
            self.total_chambers = group.chambers.len();
            for ch in &group.chambers {
                self.prev_poppet_states.insert(ch.num, ch.poppet_state);
                self.prev_online_states.insert(ch.num, ch.active_online);
            }
            for v in Self::active_vals_of(group) {
                self.pulse_active.insert((0, v), now_ms);
                self.pulse_last_edge_at.insert(0, now_ms);
            }
            return;
        }

        self.total_chambers = group.chambers.len();
        self.observe_group_pulses(now_ms, 0, group);
        self.observe_group_chambers(now_ms, group);
    }

    fn observe_group_pulses(
        &mut self,
        now_ms: u64,
        gi: usize,
        group: &crate::model::GroupSnapshot,
    ) {
        let active_now = Self::active_vals_of(group);
        let ended: Vec<(usize, u16)> = self
            .pulse_active
            .keys()
            .copied()
            .filter(|(g, v)| *g == gi && !active_now.contains(v))
            .collect();
        for key in ended {
            if let Some(st) = self.pulse_active.remove(&key) {
                let w = now_ms.saturating_sub(st);
                if w >= 20 {
                    self.last_pulse_width_ms = Some(w);
                    if self.pulse_widths.len() >= 30 {
                        self.pulse_widths.pop_front();
                    }
                    self.pulse_widths.push_back(w);
                }
                self.last_pulse_end_at = Some(now_ms);
            }
        }
        let mut fresh: Vec<u16> = active_now
            .iter()
            .copied()
            .filter(|v| !self.pulse_active.contains_key(&(gi, *v)))
            .collect();
        fresh.sort_unstable();
        if !fresh.is_empty() && group.is_offline {
            if let Some((ch_num, down_at)) = self.active_chamber_start {
                if !self.chamber_first_pulse_recorded.contains(&ch_num) && now_ms >= down_at {
                    self.pre_pulse_delay_ms = Some(now_ms.saturating_sub(down_at));
                    self.chamber_first_pulse_recorded.insert(ch_num);
                }
            }
        }
        for v in fresh {
            if let Some(prev_edge) = self.pulse_last_edge_at.get(&gi).copied() {
                let iv = now_ms.saturating_sub(prev_edge);
                if iv >= 20 {
                    self.pulse_interval_ms = Some(iv);
                    if self.pulse_intervals.len() >= 30 {
                        self.pulse_intervals.pop_front();
                    }
                    self.pulse_intervals.push_back(iv);
                }
            }
            self.pulse_last_edge_at.insert(gi, now_ms);
            self.pulse_active.insert((gi, v), now_ms);
        }
    }

    #[allow(dead_code)]
    pub fn observe(&mut self, frame: &DecodedFrame) {
        if frame.is_preview || frame.groups.is_empty() {
            return;
        }
        self.observe_group(frame.sample_ms, &frame.groups[0]);
    }

    fn observe_group_chambers(&mut self, now_ms: u64, group: &crate::model::GroupSnapshot) {
        for ch in &group.chambers {
            let (started, lifted) = if group.is_offline {
                let prev = self
                    .prev_poppet_states
                    .get(&ch.num)
                    .copied()
                    .unwrap_or(PoppetState::Open);
                let curr = ch.poppet_state;
                self.prev_poppet_states.insert(ch.num, curr);
                (
                    prev == PoppetState::Open && curr != PoppetState::Open,
                    prev != PoppetState::Open && curr == PoppetState::Open,
                )
            } else {
                let prev = self.prev_online_states.get(&ch.num).copied().unwrap_or(false);
                let curr = ch.active_online;
                self.prev_online_states.insert(ch.num, curr);
                (!prev && curr, prev && !curr)
            };

            if started {
                self.chamber_down_starts.insert(ch.num, now_ms);
                self.chamber_first_pulse_recorded.remove(&ch.num);
                self.active_chamber_start = Some((ch.num, now_ms));
                if self.round_start_at.is_none() {
                    self.round_start_at = Some(now_ms);
                }
            }

            if lifted {
                self.chamber_first_pulse_recorded.remove(&ch.num);
                if let Some(start) = self.chamber_down_starts.remove(&ch.num) {
                    let dur = now_ms.saturating_sub(start);
                    if dur >= 100 {
                        self.chamber_cycle_ms = Some(dur);
                        self.last_completed_chamber = Some(ch.num);
                        if self.chamber_cycles.len() >= 24 {
                            self.chamber_cycles.pop_front();
                        }
                        self.chamber_cycles.push_back(dur);
                    }
                    if group.is_offline {
                        if let Some(last_end) = self.last_pulse_end_at {
                            if last_end >= start && now_ms >= last_end {
                                self.post_pulse_settle_ms = Some(now_ms.saturating_sub(last_end));
                            }
                        }
                    }
                }
                if self.active_chamber_start.map(|(n, _)| n) == Some(ch.num) {
                    self.active_chamber_start = None;
                }

                if let Some((prev_ch, prev_lift_at)) = self.last_poppet_lift {
                    if prev_ch != ch.num {
                        let iv = now_ms.saturating_sub(prev_lift_at);
                        if iv >= 100 {
                            self.poppet_lift_interval_ms = Some(iv);
                            self.poppet_lift_pair = format!("#{} → #{}", prev_ch, ch.num);
                        }
                    }
                }
                self.last_poppet_lift = Some((ch.num, now_ms));

                self.round_completed.insert(ch.num);
                if self.total_chambers > 0 && self.round_completed.len() >= self.total_chambers {
                    if let Some(rs) = self.round_start_at {
                        self.full_round_cycle_ms = Some(now_ms.saturating_sub(rs));
                    }
                    self.completed_rounds = self.completed_rounds.saturating_add(1);
                    self.round_completed.clear();
                    self.round_start_at = Some(now_ms);
                }
            }
        }
    }
}

pub fn fmt_duration_ms(ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "--".to_string();
    };
    if ms >= 60_000 {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) as f64 / 1000.0;
        format!("{}m {:.1}s", mins, secs)
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

pub struct HistoryRing {
    pub max_frames: usize,
    pub max_logs: usize,
    pub frames: VecDeque<DecodedFrame>,
    /// 从上往下按时间正序追加（最旧在队头 front，最新在队尾 back）
    pub logs: VecDeque<ChangeEvent>,
    /// 首分组（单路）时序统计（向后兼容既有 UI 入口）
    pub timing: TimingStats,
    /// 按分组/路独立维护的时序统计（双路/多路并行互不干扰）
    pub group_timings: Vec<TimingStats>,
    /// 提升阀动作与限位状态持续不一致的宽限时间（默认 3000ms，避免气动行程过渡误报）
    pub mismatch_timeout_ms: u64,
    mismatch_since: BTreeMap<(usize, u16), u64>,
    mismatch_reported: BTreeSet<(usize, u16)>,
}

impl HistoryRing {
    pub fn new(max_frames: usize, max_logs: usize) -> Self {
        Self {
            max_frames,
            max_logs,
            frames: VecDeque::with_capacity(max_frames),
            logs: VecDeque::with_capacity(max_logs),
            timing: TimingStats::default(),
            group_timings: Vec::new(),
            mismatch_timeout_ms: 3000,
            mismatch_since: BTreeMap::new(),
            mismatch_reported: BTreeSet::new(),
        }
    }

    pub fn timing_for_group(&self, idx: usize) -> Option<&TimingStats> {
        self.group_timings.get(idx)
    }

    pub fn clear_wave(&mut self) {
        self.frames.clear();
        self.timing.reset();
        self.group_timings.clear();
        self.mismatch_since.clear();
        self.mismatch_reported.clear();
    }

    /// 彻底清空波形、时序统计与变化流水（用于回放 Seek / Loop 窗口重建，避免残留重复事件）。
    pub fn clear_all(&mut self) {
        self.clear_wave();
        self.logs.clear();
    }

    /// 点表启用/取消勾选变化后，用新点表重新解码历史帧（保留原始寄存器快照、采样毫秒与时间戳），
    /// 并同步按缓冲帧顺序重算时序统计与限位超时状态。
    pub fn redecode_with_table(&mut self, table: &BmsPointTable, view_idx: usize) {
        if table.is_empty() {
            return;
        }
        self.timing.reset();
        self.group_timings.clear();
        self.mismatch_since.clear();
        self.mismatch_reported.clear();
        let mut dummy_events = Vec::new();
        for i in 0..self.frames.len() {
            if self.frames[i].is_preview {
                continue;
            }
            let ts = self.frames[i].timestamp.clone();
            let tick = self.frames[i].tick;
            let sample_ms = self.frames[i].sample_ms;
            let regs = self.frames[i].registers.clone();
            let prev = self.frames[i].prev_registers.clone();
            let next =
                crate::decoder::decode_frame_at(table, view_idx, &regs, &prev, tick, sample_ms, ts);
            self.check_action_limit_mismatch(sample_ms, &next, &mut dummy_events);
            if self.group_timings.len() != next.groups.len() {
                self.group_timings
                    .resize_with(next.groups.len(), TimingStats::default);
            }
            for (gi, g) in next.groups.iter().enumerate() {
                self.group_timings[gi].observe_group(sample_ms, g);
            }
            if let Some(first) = next.groups.first() {
                self.timing.observe_group(sample_ms, first);
            }
            self.frames[i] = next;
        }
    }

    /// 按时间轴自定义窗口拍数扩容历史缓存（只增不减，不做固定预设限制）。
    /// 不预分配巨量内存：VecDeque 随实际采样逐步增长。
    pub fn ensure_frame_capacity(&mut self, desired: usize) {
        if desired > self.max_frames {
            self.max_frames = desired;
        }
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    pub fn push_info(&mut self, ts: String, msg: String) {
        self.push_log(ChangeEvent {
            timestamp: ts,
            kind: EventKind::Info,
            addr: "-".into(),
            message: msg,
        });
    }

    /// 推入一帧新采样，返回本次是否新增了变化流水（供 UI 自动滚到底部）
    pub fn push_frame(&mut self, frame: DecodedFrame) -> bool {
        let mut new_events = self
            .frames
            .back()
            .map(|prev| collect_diff_events(prev, &frame))
            .unwrap_or_default();
        if !frame.is_preview {
            let now_ms = frame.sample_ms;
            self.check_action_limit_mismatch(now_ms, &frame, &mut new_events);
            if self.group_timings.len() != frame.groups.len() {
                self.group_timings
                    .resize_with(frame.groups.len(), TimingStats::default);
            }
            for (gi, g) in frame.groups.iter().enumerate() {
                self.group_timings[gi].observe_group(now_ms, g);
            }
            if let Some(first) = frame.groups.first() {
                self.timing.observe_group(now_ms, first);
            }
        }
        let added = !new_events.is_empty();
        for ev in new_events {
            self.push_log(ev);
        }
        if self.frames.len() >= self.max_frames {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
        added
    }

    fn check_action_limit_mismatch(
        &mut self,
        now_ms: u64,
        frame: &DecodedFrame,
        out: &mut Vec<ChangeEvent>,
    ) {
        let mut seen = BTreeSet::new();
        for (gi, g) in frame.groups.iter().enumerate() {
            if !g.is_offline {
                continue;
            }
            let timeout_ms = if g.mismatch_timeout_ms > 0 {
                g.mismatch_timeout_ms
            } else {
                self.mismatch_timeout_ms
            };
            let short_name = g.name.split('·').next().unwrap_or(&g.name).trim();
            for ch in &g.chambers {
                let key = (gi, ch.num);
                if ch.action_limit_mismatch {
                    seen.insert(key);
                    let start = *self.mismatch_since.entry(key).or_insert(now_ms);
                    let elapsed = now_ms.saturating_sub(start);
                    if elapsed >= timeout_ms && self.mismatch_reported.insert(key) {
                        out.push(ChangeEvent {
                            timestamp: frame.timestamp.clone(),
                            kind: EventKind::Anomaly,
                            addr: g.poppet_addr_label.clone(),
                            message: format!(
                                "{} {}#箱 提升阀动作({})与限位({})持续不一致已超过 {}ms",
                                short_name,
                                ch.num,
                                coil_state_label(ch.coil_state),
                                limit_state_label(ch.limit_state),
                                timeout_ms
                            ),
                        });
                    }
                } else {
                    self.mismatch_since.remove(&key);
                    self.mismatch_reported.remove(&key);
                }
            }
        }
        self.mismatch_since.retain(|k, _| seen.contains(k));
        self.mismatch_reported.retain(|k| seen.contains(k));
    }

    pub fn latest(&self) -> Option<&DecodedFrame> {
        self.frames.back()
    }

    fn push_log(&mut self, ev: ChangeEvent) {
        if self.logs.len() >= self.max_logs {
            self.logs.pop_front();
        }
        self.logs.push_back(ev);
    }
}

pub fn coil_state_label(s: PoppetState) -> &'static str {
    match s {
        PoppetState::Open => "失电",
        PoppetState::Closed => "得电",
        PoppetState::Transition => "线圈00",
        PoppetState::Conflict => "冲突11",
        PoppetState::None => "-",
    }
}

pub fn limit_state_label(s: PoppetState) -> &'static str {
    match s {
        PoppetState::Open => "开到位",
        PoppetState::Closed => "关到位",
        PoppetState::Transition => "过渡00",
        PoppetState::Conflict => "冲突11",
        PoppetState::None => "-",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::decode_frame_at;
    use crate::excel::parse_bms_matrix;
    use crate::model::RegisterMap;

    fn index_table() -> crate::model::BmsPointTable {
        let rows = vec![
            vec!["箱体号A（1～2）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀A号（1～5）".into(), "Int".into(), "40015".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "index.xlsx".into()).unwrap();
        tbl.set_group_enabled("index-a", true);
        tbl
    }

    fn bitmap_table() -> crate::model::BmsPointTable {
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

    fn frame_at_ms(
        table: &crate::model::BmsPointTable,
        regs: &RegisterMap,
        tick: u64,
        sample_ms: u64,
    ) -> DecodedFrame {
        decode_frame_at(
            table,
            0,
            regs,
            regs,
            tick,
            sample_ms,
            format!("00:00:{:02}.{:03}", (sample_ms / 1000) % 60, sample_ms % 1000),
        )
    }

    #[test]
    fn test_redecode_with_table_keeps_history_frames() {
        let table = bitmap_table();
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1);
        regs.insert(40028, 0b101);
        let mut ring = HistoryRing::new(64, 64);
        ring.push_frame(frame_at_ms(&table, &regs, 1, 0));
        regs.insert(40028, 0b010);
        ring.push_frame(frame_at_ms(&table, &regs, 2, 200));
        assert_eq!(ring.frames.len(), 2);
        let ticks: Vec<u64> = ring.frames.iter().map(|f| f.tick).collect();
        let sample_ms: Vec<u64> = ring.frames.iter().map(|f| f.sample_ms).collect();

        // 取消勾选脉冲阀信号（分组整体关闭）后重新解码：帧数与时间戳/拍号/sample_ms 不变，仅分组被隐藏
        let mut next = table.clone();
        next.set_group_enabled("poppet", false);
        ring.redecode_with_table(&next, 0);
        assert_eq!(ring.frames.len(), 2, "取消勾选不应清空历史曲线");
        assert_eq!(ring.frames.iter().map(|f| f.tick).collect::<Vec<_>>(), ticks);
        assert_eq!(
            ring.frames.iter().map(|f| f.sample_ms).collect::<Vec<_>>(),
            sample_ms
        );
        assert!(ring.frames.iter().all(|f| f.groups.is_empty()));
        assert!(ring.frames.iter().all(|f| f.registers.contains_key(&40028)));

        // 重新启用后历史帧恢复原样，时序统计也同步重算
        ring.redecode_with_table(&table, 0);
        assert_eq!(ring.frames.len(), 2);
        assert_eq!(ring.frames[0].groups.len(), 1);
        assert_eq!(ring.frames[0].groups[0].active_pulse_vals, vec![1, 3]);
        assert_eq!(ring.timing.pulse_interval_ms, Some(200));
    }

    #[test]
    fn test_continuous_index_pulses_without_pause() {
        // 情况1: 1-2-3-4-5 中间不停顿仍应得到每个阀的脉宽和相邻喷吹间隔
        let table = index_table();
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1);
        let mut ring = HistoryRing::new(64, 64);

        regs.insert(40015, 1);
        ring.push_frame(frame_at_ms(&table, &regs, 1, 0));
        for v in 2..=5u16 {
            regs.insert(40015, v);
            ring.push_frame(frame_at_ms(&table, &regs, v as u64, (v as u64 - 1) * 200));
        }
        assert_eq!(ring.timing.pulse_interval_ms, Some(200), "连续无停顿也要测到间隔");
        assert_eq!(ring.timing.last_pulse_width_ms, Some(200), "连续无停顿也要测到上一个阀脉宽");
        let logs: Vec<&ChangeEvent> = ring
            .logs
            .iter()
            .filter(|e| e.kind == EventKind::Pulse)
            .collect();
        assert_eq!(logs.len(), 4, "V2..V5 四个上升沿都应记喷吹");
    }

    #[test]
    fn test_index_pulse_with_pause() {
        // 情况2: 1-0-2-0-3 停顿拍自然结算脉宽
        let table = index_table();
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1);
        let mut ring = HistoryRing::new(64, 64);
        regs.insert(40015, 1);
        ring.push_frame(frame_at_ms(&table, &regs, 1, 0));
        regs.insert(40015, 0);
        ring.push_frame(frame_at_ms(&table, &regs, 2, 150));
        assert_eq!(ring.timing.last_pulse_width_ms, Some(150), "停顿拍应结算脉宽");
        assert!(ring.timing.pulse_interval_ms.is_none(), "停顿还没下一下升沿");
        regs.insert(40015, 2);
        ring.push_frame(frame_at_ms(&table, &regs, 3, 500));
        assert_eq!(ring.timing.pulse_interval_ms, Some(500), "间隔应含停顿拍");
    }

    #[test]
    fn test_bitmap_pulses_continuous_and_with_pause() {
        // 情况3/4: Bitmap 无停顿 / 有停顿 / 同拍多位
        let table = bitmap_table();
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        let mut ring = HistoryRing::new(64, 64);
        regs.insert(40028, 0b001);
        ring.push_frame(frame_at_ms(&table, &regs, 1, 0));
        regs.insert(40028, 0b010);
        ring.push_frame(frame_at_ms(&table, &regs, 2, 120));
        assert_eq!(ring.timing.last_pulse_width_ms, Some(120));
        assert_eq!(ring.timing.pulse_interval_ms, Some(120));
        regs.insert(40028, 0);
        ring.push_frame(frame_at_ms(&table, &regs, 3, 250));
        assert_eq!(ring.timing.last_pulse_width_ms, Some(130));
        regs.insert(40028, 0b101);
        ring.push_frame(frame_at_ms(&table, &regs, 4, 620));
        assert_eq!(ring.timing.pulse_interval_ms, Some(500));
        // 同拍多位都应记录上升沿日志
        let last_logs: Vec<&ChangeEvent> = ring
            .logs
            .iter()
            .rev()
            .take(2)
            .filter(|e| e.kind == EventKind::Pulse)
            .collect();
        assert_eq!(last_logs.len(), 2, "同拍位置 1 和 3 两个阀都要记喷吹");
    }

    #[test]
    fn test_multi_group_timings_are_tracked_independently() {
        let rows = vec![
            vec!["箱体号A（1～2）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀A号（1～3）".into(), "Int".into(), "40015".into(), "".into()],
            vec!["箱体号B（1～2）".into(), "Int".into(), "40011".into(), "".into()],
            vec!["脉冲阀B号（1～3）".into(), "Int".into(), "40017".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "dual.xlsx".into()).unwrap();
        tbl.set_group_enabled("index-a", true);
        tbl.set_group_enabled("index-b", true);

        let mut ring = HistoryRing::new(64, 64);
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1);
        regs.insert(40015, 1);
        regs.insert(40011, 2);
        regs.insert(40017, 1);
        ring.push_frame(frame_at_ms(&tbl, &regs, 1, 0));

        // 仅 B 路脉冲阀推进，A 路保持不变
        regs.insert(40017, 2);
        ring.push_frame(frame_at_ms(&tbl, &regs, 2, 300));

        assert_eq!(ring.group_timings.len(), 2);
        assert!(
            ring.group_timings[0].pulse_interval_ms.is_none(),
            "A 路未动作，不应被 B 路脉冲污染"
        );
        assert_eq!(
            ring.group_timings[1].pulse_interval_ms,
            Some(300),
            "B 路应独立统计到脉冲间隔"
        );
    }

    #[test]
    fn test_action_limit_mismatch_respects_timeout_debounce() {
        let rows = vec![
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
            vec!["提升阀1开到位".into(), "Bool".into(), "40022:0".into(), "".into()],
            vec!["提升阀1关到位".into(), "Bool".into(), "40023:0".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "dual_poppet.xlsx".into()).unwrap();
        tbl.set_group_enabled("poppet", true);

        let mut ring = HistoryRing::new(64, 64);
        ring.mismatch_timeout_ms = 3000;
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        regs.insert(40022, 1);
        regs.insert(40023, 0);
        ring.push_frame(frame_at_ms(&tbl, &regs, 1, 1000));
        ring.push_frame(frame_at_ms(&tbl, &regs, 2, 3500));
        assert!(
            ring.logs.iter().all(|e| e.kind != EventKind::Anomaly),
            "未超过宽限时间不应误报"
        );

        ring.push_frame(frame_at_ms(&tbl, &regs, 3, 4100));
        assert!(
            ring.logs
                .iter()
                .any(|e| e.kind == EventKind::Anomaly && e.message.contains("持续不一致")),
            "超过宽限时间应触发不一致告警"
        );
    }

    #[test]
    fn test_timing_stats_physical_time_invariant_under_fast_playback() {
        // 模拟 10 倍速/瞬时回放：墙钟耗时 <1ms，但物理 sample_ms 跨度 12s，
        // 脉宽、喷吹间隔、单箱周期与当前在运耗时均应严格等于物理毫秒。
        let table = bitmap_table();
        let mut ring = HistoryRing::new(64, 64);
        let mut regs = RegisterMap::new();

        // t=0: 1#箱开
        regs.insert(40020, 0);
        regs.insert(40021, 1);
        regs.insert(40028, 0);
        ring.push_frame(frame_at_ms(&table, &regs, 1, 0));

        // t=1000: 1#箱下压关闭 + V1 喷吹
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        regs.insert(40028, 0b001);
        ring.push_frame(frame_at_ms(&table, &regs, 2, 1000));
        assert_eq!(ring.timing.live_chamber_elapsed(1500), Some((1, 500)));

        // t=1200: V1 结束 (脉宽 200ms)
        regs.insert(40028, 0);
        ring.push_frame(frame_at_ms(&table, &regs, 3, 1200));
        assert_eq!(ring.timing.last_pulse_width_ms, Some(200));

        // t=4000: V2 喷吹 (间隔 3000ms)
        regs.insert(40028, 0b010);
        ring.push_frame(frame_at_ms(&table, &regs, 4, 4000));
        assert_eq!(ring.timing.pulse_interval_ms, Some(3000));

        // t=13000: 1#箱抬升复位 (单箱周期 12000ms)
        regs.insert(40020, 0);
        regs.insert(40021, 1);
        regs.insert(40028, 0);
        ring.push_frame(frame_at_ms(&table, &regs, 5, 13000));
        assert_eq!(ring.timing.chamber_cycle_ms, Some(12000));
        assert_eq!(ring.timing.live_chamber_elapsed(13500), None);
    }
}

fn group_pulse_set(g: &crate::model::GroupSnapshot) -> BTreeSet<u16> {
    if !g.active_pulse_vals.is_empty() {
        return g.active_pulse_vals.iter().copied().collect();
    }
    let mut set = BTreeSet::new();
    for ch in &g.chambers {
        for vl in &ch.valves {
            if vl.firing {
                set.insert(vl.num);
            }
        }
    }
    set
}

fn collect_diff_events(prev: &DecodedFrame, curr: &DecodedFrame) -> Vec<ChangeEvent> {
    let mut out = Vec::new();
    for (g_prev, g_curr) in prev.groups.iter().zip(curr.groups.iter()) {
        let short_name = g_curr.name.split('·').next().unwrap_or(&g_curr.name).trim();
        // 脉冲阀上升沿严格按实际信号（序号值 / Bitmap 逐位）记录，不依赖箱体号是否在动作
        let prev_pulses = group_pulse_set(g_prev);
        let curr_pulses = group_pulse_set(g_curr);
        for v in curr_pulses.difference(&prev_pulses) {
            let firing_ch = g_curr
                .chambers
                .iter()
                .find(|c| c.valves.iter().any(|vl| vl.num == *v && vl.firing))
                .map(|c| c.num)
                .or_else(|| (g_curr.active_ch_num > 0).then_some(g_curr.active_ch_num));
            let mismatch = g_curr.pulse_mismatch
                || g_curr
                    .chambers
                    .iter()
                    .any(|c| c.valves.iter().any(|vl| vl.num == *v && vl.mismatch));
            let message = match firing_ch {
                Some(ch) if ch > 0 => {
                    format!("{} {}#箱 脉冲阀 V{} 喷吹", short_name, ch, v)
                }
                _ => format!("{} 脉冲阀 V{} 喷吹", short_name, v),
            };
            out.push(ChangeEvent {
                timestamp: curr.timestamp.clone(),
                kind: if mismatch {
                    EventKind::Anomaly
                } else {
                    EventKind::Pulse
                },
                addr: g_curr.pulse_addr_label.clone(),
                message,
            });
        }
        for (c_prev, c_curr) in g_prev.chambers.iter().zip(g_curr.chambers.iter()) {
            if g_curr.is_offline {
                if c_prev.coil_state != c_curr.coil_state
                    && (c_prev.coil_state != PoppetState::None
                        || c_curr.coil_state != PoppetState::None)
                {
                    let kind = if c_curr.coil_state == PoppetState::Conflict {
                        EventKind::Anomaly
                    } else {
                        EventKind::Poppet
                    };
                    out.push(ChangeEvent {
                        timestamp: curr.timestamp.clone(),
                        kind,
                        addr: g_curr.poppet_addr_label.clone(),
                        message: format!(
                            "{} {}#箱 提升阀线圈: {} → {}",
                            short_name,
                            c_curr.num,
                            coil_state_label(c_prev.coil_state),
                            coil_state_label(c_curr.coil_state)
                        ),
                    });
                }

                if c_prev.limit_state != c_curr.limit_state
                    && (c_prev.limit_state != PoppetState::None
                        || c_curr.limit_state != PoppetState::None)
                {
                    let kind = if c_curr.limit_state == PoppetState::Conflict {
                        EventKind::Anomaly
                    } else {
                        EventKind::Poppet
                    };
                    out.push(ChangeEvent {
                        timestamp: curr.timestamp.clone(),
                        kind,
                        addr: g_curr.poppet_addr_label.clone(),
                        message: format!(
                            "{} {}#箱 提升阀限位: {} → {}",
                            short_name,
                            c_curr.num,
                            limit_state_label(c_prev.limit_state),
                            limit_state_label(c_curr.limit_state)
                        ),
                    });
                }

                if c_curr.cmd_down == Some(true) && c_prev.cmd_down != Some(true) {
                    out.push(ChangeEvent {
                        timestamp: curr.timestamp.clone(),
                        kind: EventKind::Poppet,
                        addr: g_curr.poppet_addr_label.clone(),
                        message: format!("{} {}#箱 提升阀命令: 下压触发", short_name, c_curr.num),
                    });
                }
                if c_curr.cmd_up == Some(true) && c_prev.cmd_up != Some(true) {
                    out.push(ChangeEvent {
                        timestamp: curr.timestamp.clone(),
                        kind: EventKind::Poppet,
                        addr: g_curr.poppet_addr_label.clone(),
                        message: format!("{} {}#箱 提升阀命令: 上拉触发", short_name, c_curr.num),
                    });
                }
            }
        }
    }
    out
}
