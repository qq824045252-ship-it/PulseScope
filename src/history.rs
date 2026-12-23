use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

use crate::model::{ChangeEvent, DecodedFrame, EventKind, PoppetState};

/// 100% 数据驱动的实时清灰时序统计：
/// 1. 脉冲阀实际喷吹间隔（同箱相邻喷吹上升沿间隔 + 均值 + 脉宽）
/// 2. 单箱喷吹周期（提升阀下压喷吹到抬升复位）
/// 3. 提升阀到下一个提升阀抬升间隔
/// 4. 所有箱体轮询喷吹一遍的完整周期
#[derive(Debug, Clone)]
pub struct TimingStats {
    pub active_group_key: String,
    pub total_chambers: usize,

    prev_pulse_val: u16,
    last_pulse_rise_at: Option<Instant>,
    last_pulse_ch: u16,
    pulse_rise_start: Option<Instant>,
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
            prev_pulse_val: 0,
            last_pulse_rise_at: None,
            last_pulse_ch: 0,
            pulse_rise_start: None,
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

    pub fn observe(&mut self, frame: &DecodedFrame) {
        if frame.is_preview {
            return;
        }
        let Some(group) = frame.groups.first() else {
            return;
        };

        let key = format!("{}#{}", group.name, group.chambers.len());
        if self.active_group_key != key {
            self.reset();
            self.active_group_key = key;
            self.total_chambers = group.chambers.len();
            for ch in &group.chambers {
                self.prev_poppet_states.insert(ch.num, ch.poppet_state);
                self.prev_online_states.insert(ch.num, ch.active_online);
            }
            self.prev_pulse_val = group.active_pulse_val;
            return;
        }

        let now = Instant::now();
        self.total_chambers = group.chambers.len();

        let curr_pulse = group.active_pulse_val;
        let curr_ch = group.active_ch_num;
        if curr_pulse > 0 && curr_pulse != self.prev_pulse_val {
            if let Some(prev_rise) = self.last_pulse_rise_at {
                if self.last_pulse_ch == curr_ch || curr_ch == 0 {
                    let iv = now.duration_since(prev_rise).as_millis() as u64;
                    if iv >= 20 {
                        self.pulse_interval_ms = Some(iv);
                        if self.pulse_intervals.len() >= 30 {
                            self.pulse_intervals.pop_front();
                        }
                        self.pulse_intervals.push_back(iv);
                    }
                }
            }
            self.last_pulse_rise_at = Some(now);
            self.last_pulse_ch = curr_ch;
            self.pulse_rise_start = Some(now);
        } else if curr_pulse == 0 && self.prev_pulse_val > 0 {
            if let Some(st) = self.pulse_rise_start.take() {
                let w = now.duration_since(st).as_millis() as u64;
                if w >= 20 {
                    self.last_pulse_width_ms = Some(w);
                }
            }
        }
        self.prev_pulse_val = curr_pulse;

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
    pub timing: TimingStats,
}

impl HistoryRing {
    pub fn new(max_frames: usize, max_logs: usize) -> Self {
        Self {
            max_frames,
            max_logs,
            frames: VecDeque::with_capacity(max_frames),
            logs: VecDeque::with_capacity(max_logs),
            timing: TimingStats::default(),
        }
    }

    pub fn clear_wave(&mut self) {
        self.frames.clear();
        self.timing.reset();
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
        let new_events = self
            .frames
            .back()
            .map(|prev| collect_diff_events(prev, &frame))
            .unwrap_or_default();
        let added = !new_events.is_empty();
        for ev in new_events {
            self.push_log(ev);
        }
        self.timing.observe(&frame);
        if self.frames.len() >= self.max_frames {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
        added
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

fn coil_state_label(s: PoppetState) -> &'static str {
    match s {
        PoppetState::Open => "失电",
        PoppetState::Closed => "得电",
        PoppetState::Transition => "线圈00",
        PoppetState::Conflict => "冲突11",
        PoppetState::None => "-",
    }
}

fn limit_state_label(s: PoppetState) -> &'static str {
    match s {
        PoppetState::Open => "开到位",
        PoppetState::Closed => "关到位",
        PoppetState::Transition => "过渡00",
        PoppetState::Conflict => "冲突11",
        PoppetState::None => "-",
    }
}

fn collect_diff_events(prev: &DecodedFrame, curr: &DecodedFrame) -> Vec<ChangeEvent> {
    let mut out = Vec::new();
    for (g_prev, g_curr) in prev.groups.iter().zip(curr.groups.iter()) {
        let short_name = g_curr.name.split('·').next().unwrap_or(&g_curr.name).trim();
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

            for (v_prev, v_curr) in c_prev.valves.iter().zip(c_curr.valves.iter()) {
                if v_curr.firing && !v_prev.firing {
                    out.push(ChangeEvent {
                        timestamp: curr.timestamp.clone(),
                        kind: if v_curr.mismatch {
                            EventKind::Anomaly
                        } else {
                            EventKind::Pulse
                        },
                        addr: g_curr.pulse_addr_label.clone(),
                        message: format!(
                            "{} {}#箱 脉冲阀 V{} 喷吹",
                            short_name, c_curr.num, v_curr.num
                        ),
                    });
                }
            }
        }
    }
    out
}
