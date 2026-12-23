use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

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

    /// 每个分组最近一次脉冲阀上升沿时间（用于计算相邻喷吹间隔）
    pulse_last_edge_at: BTreeMap<usize, Instant>,
    /// (分组序号, 阀号) → 本阀上升沿时间（逐阀独立计算脉宽）
    pulse_active: BTreeMap<(usize, u16), Instant>,
    pub pulse_interval_ms: Option<u64>,
    pub last_pulse_width_ms: Option<u64>,
    pulse_intervals: VecDeque<u64>,

    prev_poppet_states: BTreeMap<u16, PoppetState>,
    prev_online_states: BTreeMap<u16, bool>,
    chamber_down_starts: BTreeMap<u16, Instant>,
    active_chamber_start: Option<(u16, Instant)>,
    pub chamber_cycle_ms: Option<u64>,
    pub last_completed_chamber: Option<u16>,
    chamber_cycles: VecDeque<u64>,

    last_poppet_lift: Option<(u16, Instant)>,
    pub poppet_lift_interval_ms: Option<u64>,
    pub poppet_lift_pair: String,

    round_start_at: Option<Instant>,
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

    pub fn avg_chamber_cycle_ms(&self) -> Option<u64> {
        if self.chamber_cycles.is_empty() {
            return None;
        }
        let sum: u64 = self.chamber_cycles.iter().copied().sum();
        Some(sum / self.chamber_cycles.len() as u64)
    }

    pub fn live_chamber_elapsed(&self) -> Option<(u16, u64)> {
        self.active_chamber_start
            .map(|(ch, st)| (ch, st.elapsed().as_millis() as u64))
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
    pub fn observe_group(&mut self, now: Instant, group: &crate::model::GroupSnapshot) {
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
                self.pulse_active.insert((0, v), now);
                self.pulse_last_edge_at.insert(0, now);
            }
            return;
        }

        self.total_chambers = group.chambers.len();
        self.observe_group_pulses(now, 0, group);
        self.observe_group_chambers(now, group);
    }

    fn observe_group_pulses(&mut self, now: Instant, gi: usize, group: &crate::model::GroupSnapshot) {
        let active_now = Self::active_vals_of(group);
        let ended: Vec<(usize, u16)> = self
            .pulse_active
            .keys()
            .copied()
            .filter(|(g, v)| *g == gi && !active_now.contains(v))
            .collect();
        for key in ended {
            if let Some(st) = self.pulse_active.remove(&key) {
                let w = now.duration_since(st).as_millis() as u64;
                if w >= 20 {
                    self.last_pulse_width_ms = Some(w);
                }
            }
        }
        let mut fresh: Vec<u16> = active_now
            .iter()
            .copied()
            .filter(|v| !self.pulse_active.contains_key(&(gi, *v)))
            .collect();
        fresh.sort_unstable();
        for v in fresh {
            if let Some(prev_edge) = self.pulse_last_edge_at.get(&gi).copied() {
                let iv = now.duration_since(prev_edge).as_millis() as u64;
                if iv >= 20 {
                    self.pulse_interval_ms = Some(iv);
                    if self.pulse_intervals.len() >= 30 {
                        self.pulse_intervals.pop_front();
                    }
                    self.pulse_intervals.push_back(iv);
                }
            }
            self.pulse_last_edge_at.insert(gi, now);
            self.pulse_active.insert((gi, v), now);
        }
    }

    #[allow(dead_code)]
    pub fn observe(&mut self, frame: &DecodedFrame) {
        if frame.is_preview || frame.groups.is_empty() {
            return;
        }
        let now = Instant::now();
        self.observe_group(now, &frame.groups[0]);
    }

    fn observe_group_chambers(&mut self, now: Instant, group: &crate::model::GroupSnapshot) {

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
                self.chamber_down_starts.insert(ch.num, now);
                self.active_chamber_start = Some((ch.num, now));
                if self.round_start_at.is_none() {
                    self.round_start_at = Some(now);
                }
            }

            if lifted {
                if let Some(start) = self.chamber_down_starts.remove(&ch.num) {
                    let dur = now.duration_since(start).as_millis() as u64;
                    if dur >= 100 {
                        self.chamber_cycle_ms = Some(dur);
                        self.last_completed_chamber = Some(ch.num);
                        if self.chamber_cycles.len() >= 24 {
                            self.chamber_cycles.pop_front();
                        }
                        self.chamber_cycles.push_back(dur);
                    }
                }
                if self.active_chamber_start.map(|(n, _)| n) == Some(ch.num) {
                    self.active_chamber_start = None;
                }

                if let Some((prev_ch, prev_lift_at)) = self.last_poppet_lift {
                    if prev_ch != ch.num {
                        let iv = now.duration_since(prev_lift_at).as_millis() as u64;
                        if iv >= 100 {
                            self.poppet_lift_interval_ms = Some(iv);
                            self.poppet_lift_pair = format!("#{} → #{}", prev_ch, ch.num);
                        }
                    }
                }
                self.last_poppet_lift = Some((ch.num, now));

                self.round_completed.insert(ch.num);
                if self.total_chambers > 0 && self.round_completed.len() >= self.total_chambers {
                    if let Some(rs) = self.round_start_at {
                        self.full_round_cycle_ms = Some(now.duration_since(rs).as_millis() as u64);
                    }
                    self.completed_rounds = self.completed_rounds.saturating_add(1);
                    self.round_completed.clear();
                    self.round_start_at = Some(now);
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
    mismatch_since: BTreeMap<(usize, u16), Instant>,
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

    /// 点表启用/取消勾选变化后，用新点表重新解码历史帧（保留原始寄存器快照与时间戳）。
    ///
    /// 这样取消某个信号/分组时只是隐藏对应轨道，已有曲线不会被清空重画。
    pub fn redecode_with_table(&mut self, table: &BmsPointTable, view_idx: usize) {
        if table.is_empty() {
            return;
        }
        for frame in self.frames.iter_mut() {
            if frame.is_preview {
                continue;
            }
            let ts = frame.timestamp.clone();
            let tick = frame.tick;
            let regs = frame.registers.clone();
            let prev = frame.prev_registers.clone();
            let mut next = crate::decoder::decode_frame(table, view_idx, &regs, &prev, tick);
            next.timestamp = ts;
            *frame = next;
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
            let now = Instant::now();
            self.check_action_limit_mismatch(now, &frame, &mut new_events);
            if self.group_timings.len() != frame.groups.len() {
                self.group_timings
                    .resize_with(frame.groups.len(), TimingStats::default);
            }
            for (gi, g) in frame.groups.iter().enumerate() {
                self.group_timings[gi].observe_group(now, g);
            }
            if let Some(first) = frame.groups.first() {
                self.timing.observe_group(now, first);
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
        now: Instant,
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
                    let start = *self.mismatch_since.entry(key).or_insert(now);
                    let elapsed = now.duration_since(start).as_millis() as u64;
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
    use crate::decoder::decode_frame;
    use crate::excel::parse_bms_matrix;
    use crate::model::RegisterMap;
    use std::thread::sleep;
    use std::time::Duration;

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

    fn frame_at(table: &crate::model::BmsPointTable, regs: &RegisterMap, tick: u64) -> DecodedFrame {
        decode_frame(table, 0, regs, regs, tick)
    }

    #[test]
    fn test_redecode_with_table_keeps_history_frames() {
        let table = bitmap_table();
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1);
        regs.insert(40028, 0b101);
        let mut ring = HistoryRing::new(64, 64);
        ring.push_frame(frame_at(&table, &regs, 1));
        regs.insert(40028, 0b010);
        ring.push_frame(frame_at(&table, &regs, 2));
        assert_eq!(ring.frames.len(), 2);
        let ticks: Vec<u64> = ring.frames.iter().map(|f| f.tick).collect();

        // 取消勾选脉冲阀信号（分组整体关闭）后重新解码：帧数与时间戳/拍号不变，仅分组被隐藏
        let mut next = table.clone();
        next.set_group_enabled("poppet", false);
        ring.redecode_with_table(&next, 0);
        assert_eq!(ring.frames.len(), 2, "取消勾选不应清空历史曲线");
        assert_eq!(ring.frames.iter().map(|f| f.tick).collect::<Vec<_>>(), ticks);
        assert!(ring.frames.iter().all(|f| f.groups.is_empty()));
        assert!(ring.frames.iter().all(|f| f.registers.contains_key(&40028)));

        // 重新启用后历史帧恢复原样
        ring.redecode_with_table(&table, 0);
        assert_eq!(ring.frames.len(), 2);
        assert_eq!(ring.frames[0].groups.len(), 1);
        assert_eq!(ring.frames[0].groups[0].active_pulse_vals, vec![1, 3]);
    }

    #[test]
    fn test_continuous_index_pulses_without_pause() {
        // 情况1: 1-2-3-4-5 中间不停顿仍应得到每个阀的脉宽和相邻喷吹间隔
        let table = index_table();
        let mut regs = RegisterMap::new();
        regs.insert(40009, 1);
        let mut ring = HistoryRing::new(64, 64);

        regs.insert(40015, 1);
        ring.push_frame(frame_at(&table, &regs, 1));
        for v in 2..=5u16 {
            sleep(Duration::from_millis(30));
            regs.insert(40015, v);
            ring.push_frame(frame_at(&table, &regs, v as u64));
        }
        assert!(ring.timing.pulse_interval_ms.is_some(), "连续无停顿也要测到间隔");
        assert!(ring.timing.last_pulse_width_ms.is_some(), "连续无停顿也要测到上一个阀脉宽");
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
        ring.push_frame(frame_at(&table, &regs, 1));
        sleep(Duration::from_millis(30));
        regs.insert(40015, 0);
        ring.push_frame(frame_at(&table, &regs, 2));
        let w = ring.timing.last_pulse_width_ms.expect("停顿拍应结算脉宽");
        assert!(w >= 20);
        assert!(ring.timing.pulse_interval_ms.is_none(), "停顿还没下一下升沿");
        sleep(Duration::from_millis(30));
        regs.insert(40015, 2);
        ring.push_frame(frame_at(&table, &regs, 3));
        assert!(ring.timing.pulse_interval_ms.unwrap() >= 40, "间隔应含停顿拍");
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
        ring.push_frame(frame_at(&table, &regs, 1));
        sleep(Duration::from_millis(30));
        regs.insert(40028, 0b010);
        ring.push_frame(frame_at(&table, &regs, 2));
        assert!(ring.timing.last_pulse_width_ms.is_some());
        assert!(ring.timing.pulse_interval_ms.is_some());
        sleep(Duration::from_millis(30));
        regs.insert(40028, 0);
        ring.push_frame(frame_at(&table, &regs, 3));
        let w = ring.timing.last_pulse_width_ms.unwrap();
        assert!(w >= 20);
        sleep(Duration::from_millis(30));
        regs.insert(40028, 0b101);
        ring.push_frame(frame_at(&table, &regs, 4));
        assert!(ring.timing.pulse_interval_ms.unwrap() >= 40);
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
        ring.push_frame(frame_at(&tbl, &regs, 1));

        // 仅 B 路脉冲阀推进，A 路保持不变
        sleep(Duration::from_millis(30));
        regs.insert(40017, 2);
        ring.push_frame(frame_at(&tbl, &regs, 2));

        assert_eq!(ring.group_timings.len(), 2);
        assert!(
            ring.group_timings[0].pulse_interval_ms.is_none(),
            "A 路未动作，不应被 B 路脉冲污染"
        );
        assert!(
            ring.group_timings[1].pulse_interval_ms.is_some(),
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
        ring.mismatch_timeout_ms = 40;
        let mut regs = RegisterMap::new();
        regs.insert(40020, 1);
        regs.insert(40021, 0);
        regs.insert(40022, 1);
        regs.insert(40023, 0);
        ring.push_frame(frame_at(&tbl, &regs, 1));
        assert!(
            ring.logs.iter().all(|e| e.kind != EventKind::Anomaly),
            "未超过宽限时间不应误报"
        );

        sleep(Duration::from_millis(50));
        ring.push_frame(frame_at(&tbl, &regs, 2));
        assert!(
            ring.logs
                .iter()
                .any(|e| e.kind == EventKind::Anomaly && e.message.contains("持续不一致")),
            "超过宽限时间应触发不一致告警"
        );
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
