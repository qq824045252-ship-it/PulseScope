use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

mod matrix_bitmap_serde {
    use super::BitBinding;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S>(
        map: &BTreeMap<(u16, u16), BitBinding>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let items: Vec<((u16, u16), &BitBinding)> = map.iter().map(|(&k, v)| (k, v)).collect();
        items.serialize(serializer)
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<(u16, u16), BitBinding>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let items = Vec::<((u16, u16), BitBinding)>::deserialize(deserializer)?;
        Ok(items.into_iter().collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitBinding {
    pub addr: u16,
    pub bit: u8,
    pub polarity_high: bool,
    pub desc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalogChannel {
    pub name: String,
    pub addr: u16,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexBinding {
    pub addr: u16,
    pub max_val: u16,
    pub base: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedRowInfo {
    pub desc: String,
    pub tag: String,
    pub addr_str: String,
    pub is_bitmap: bool,
    pub note: String,
}

/// 合并后的 FC03 连续读取段
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRange {
    /// 40001-based 起始地址
    pub start_addr: u16,
    /// 读取寄存器个数（<= 125）
    pub count: u16,
}

impl ReadRange {
    pub fn pdu_offset(&self) -> u16 {
        self.start_addr.saturating_sub(40001)
    }

    pub fn end_addr(&self) -> u16 {
        self.start_addr + self.count.saturating_sub(1)
    }
}

/// 将一组 40001-based 寄存器地址合并为连续 FC03 读段（相邻间隔 <= max_gap 且总长 <= max_words）。
pub fn coalesce_addr_set(
    addrs: BTreeSet<u16>,
    max_gap: u16,
    max_words: u16,
) -> Vec<ReadRange> {
    let mut ranges: Vec<ReadRange> = Vec::new();
    for addr in addrs {
        if addr < 40001 {
            continue;
        }
        if let Some(last) = ranges.last_mut() {
            let end = last.end_addr();
            if addr <= end {
                continue;
            }
            let gap = addr - end - 1;
            let new_count = addr - last.start_addr + 1;
            if gap <= max_gap && new_count <= max_words {
                last.count = new_count;
                continue;
            }
        }
        ranges.push(ReadRange {
            start_addr: addr,
            count: 1,
        });
    }
    ranges
}

/// 数据驱动的箱体信号来源（完全由导入的 Excel 点表动态生成）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ChamberSource {
    /// 离线喷吹：提升阀 Bitmap —— 三组独立信号对，绝不混用或覆盖：
    /// 1. 线圈对: coil_on(得电) / coil_off(失电)
    /// 2. 限位对: limit_open(开到位/上限) / limit_close(关到位/下限)
    /// 3. 命令对: cmd_down(下压) / cmd_up(上拉)
    PoppetBitmap {
        coil_on: BTreeMap<u16, BitBinding>,
        coil_off: BTreeMap<u16, BitBinding>,
        limit_open: BTreeMap<u16, BitBinding>,
        limit_close: BTreeMap<u16, BitBinding>,
        cmd_down: BTreeMap<u16, BitBinding>,
        cmd_up: BTreeMap<u16, BitBinding>,
    },
    /// 在线喷吹：箱体 Bitmap
    OnlineBitmap(BTreeMap<u16, BitBinding>),
    /// 在线喷吹：箱体序号寄存器 (Int)
    OnlineIndex(IndexBinding),
}

/// 数据驱动的脉冲阀信号来源（支持 n+m Bitmap、n+m Index、n×m 矩阵 Bitmap）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PulseSource {
    SharedBitmap(BTreeMap<u16, BitBinding>),
    SharedIndex(IndexBinding),
    MatrixBitmap(#[serde(with = "matrix_bitmap_serde")] BTreeMap<(u16, u16), BitBinding>),
    None,
}

/// 单个清灰分组定义（由点表或配置引导生成，每路独立）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSpec {
    pub name: String,
    pub chamber_count: u16,
    pub valve_count: u16,
    pub poppet_polarity: PoppetPolarity,
    /// 本路提升阀动作/限位不一致的宽限时间（ms），0 表示沿用全局默认
    pub mismatch_timeout_ms: u64,
    pub chamber_source: ChamberSource,
    pub pulse_source: PulseSource,
}

/// 从点表识别出的候选监控分组（默认不启用，由用户勾选实际使用的点位）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupOption {
    pub key: String,
    pub group: GroupSpec,
}

/// 顶部通道视图（由点表动态生成，仅包含用户启用后的分组）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewSpec {
    pub id: String,
    pub label: String,
    pub groups: Vec<GroupSpec>,
}

/// 提升阀动作信号极性（不同厂家/气动阀存在得电关闭与得电打开两种接法）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PoppetPolarity {
    /// 默认：得电 = 下压关闭离线，失电 = 抬升打开过滤
    #[default]
    EnergizeToClose,
    /// 反向：得电 = 抬升打开过滤，失电 = 下压关闭离线
    EnergizeToOpen,
}

/// 统一的点表结构：完全数据驱动
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BmsPointTable {
    pub poppet_polarity: PoppetPolarity,
    pub source_name: String,
    pub effective_rows: Vec<ParsedRowInfo>,
    pub analogs: Vec<AnalogChannel>,
    /// 除尘器整机运行状态位点（如有）
    pub status_bits: Vec<BitBinding>,
    /// 动态生成的视图列表（每个视图包含 1..N 个分组）
    pub views: Vec<ViewSpec>,
    /// 点表中识别出的全部候选分组（点表只是列出所有点位，不一定都是实际使用的）
    pub group_options: Vec<GroupOption>,
    /// 用户勾选的实际使用分组 key 集合
    pub enabled_groups: BTreeSet<String>,
    /// 用户勾选的细分信号 key 集合（如提升阀得电/失电）
    pub enabled_signals: BTreeSet<String>,
    /// 用户勾选的模拟量点位地址集合（点表仅列出全部模拟量，不一定都投用）
    pub enabled_analogs: BTreeSet<u16>,
    /// 提升阀三组独立点位映射（电磁阀线圈 / 行程限位 / 控制命令）
    pub poppet_coil_on: BTreeMap<u16, BitBinding>,
    pub poppet_coil_off: BTreeMap<u16, BitBinding>,
    pub poppet_limit_open: BTreeMap<u16, BitBinding>,
    pub poppet_limit_close: BTreeMap<u16, BitBinding>,
    pub poppet_cmd_down: BTreeMap<u16, BitBinding>,
    pub poppet_cmd_up: BTreeMap<u16, BitBinding>,
    pub pulse_bitmap: BTreeMap<u16, BitBinding>,
    pub left_ch_bitmap: BTreeMap<u16, BitBinding>,
    pub right_ch_bitmap: BTreeMap<u16, BitBinding>,
    pub chamber_a_idx: Option<IndexBinding>,
    pub chamber_b_idx: Option<IndexBinding>,
    pub pulse_a_idx: Option<IndexBinding>,
    pub pulse_b_idx: Option<IndexBinding>,
}

impl BmsPointTable {
    pub fn is_empty(&self) -> bool {
        self.effective_rows.is_empty()
    }

    pub fn has_poppet_coil(&self) -> bool {
        !self.poppet_coil_on.is_empty() || !self.poppet_coil_off.is_empty()
    }

    pub fn has_poppet_limit(&self) -> bool {
        !self.poppet_limit_open.is_empty() || !self.poppet_limit_close.is_empty()
    }
}

/// 提升阀线圈信号在 `enabled_signals` 中的键名。
/// 兼容旧点表的 `poppet` 分组（`poppet_on` / `poppet_off`），
/// 其余分组（如向导生成的 `lane-1` / `lane-2`）使用按分组隔离的键名，
/// 避免多路离线时取消某一路线圈信号影响其他路。
pub fn poppet_signal_keys(group_key: &str) -> (String, String) {
    if group_key == "poppet" {
        ("poppet_on".to_string(), "poppet_off".to_string())
    } else {
        (
            format!("{}:poppet_on", group_key),
            format!("{}:poppet_off", group_key),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFilter {
    All,
    Poppet,
    Anomaly,
}

impl LogFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Poppet => "提升阀",
            Self::Anomaly => "异常",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoppetState {
    None,
    Open,
    Closed,
    Transition,
    Conflict,
}

#[derive(Debug, Clone)]
pub struct ValveSnapshot {
    pub num: u16,
    pub firing: bool,
    pub mismatch: bool,
}

#[derive(Debug, Clone)]
pub struct ChamberSnapshot {
    pub num: u16,
    /// 主状态（有限位时优先取限位反馈，否则取线圈状态；任一冲突均上浮为 Conflict）
    pub poppet_state: PoppetState,
    /// 电磁阀线圈独立状态（得电/失电）
    pub coil_state: PoppetState,
    pub coil_on: Option<bool>,
    pub coil_off: Option<bool>,
    /// 行程限位独立状态（开到位/关到位）
    pub limit_state: PoppetState,
    pub limit_open: Option<bool>,
    pub limit_close: Option<bool>,
    /// 动作信号与状态信号（限位）同时存在且稳态不一致（供并列展示与超时告警）
    pub action_limit_mismatch: bool,
    /// 动作命令独立信号（下压/上拉）
    pub cmd_down: Option<bool>,
    pub cmd_up: Option<bool>,
    pub active_online: bool,
    pub valves: Vec<ValveSnapshot>,
}

#[derive(Debug, Clone)]
pub struct GroupSnapshot {
    pub name: String,
    pub is_offline: bool,
    pub pulse_is_bitmap: bool,
    /// 本路提升阀动作/限位不一致宽限（ms），0 表示沿用全局默认
    pub mismatch_timeout_ms: u64,
    pub poppet_addr_label: String,
    pub pulse_addr_label: String,
    /// 各子信号是否在该点表中配置
    pub has_coil_on: bool,
    pub has_coil_off: bool,
    pub has_limit_open: bool,
    pub has_limit_close: bool,
    pub has_cmd_down: bool,
    pub has_cmd_up: bool,
    pub chambers: Vec<ChamberSnapshot>,
    pub active_ch_num: u16,
    /// 当前采样拍全部处于动作/离线态的箱体号（Bitmap 可多箱同时置位，不再丢弃后续箱号）
    pub active_ch_nums: Vec<u16>,
    /// 线圈对汇总
    pub coil_on_ch: u16,
    pub coil_off_all_high: bool,
    pub coil_off_dropped_ch: u16,
    pub coil_conflict: bool,
    /// 限位对汇总
    pub limit_close_ch: u16,
    pub limit_open_all_high: bool,
    pub limit_open_dropped_ch: u16,
    pub limit_conflict: bool,
    /// 命令对汇总
    pub cmd_down_ch: u16,
    pub cmd_up_ch: u16,
    pub has_conflict: bool,
    pub active_pulse_val: u16,
    /// 当前采样拍全部处于动作态的脉冲阀号（序号源至多 1 个；Bitmap 可多位同时置位）
    pub active_pulse_vals: Vec<u16>,
    pub pulse_mismatch: bool,
}

#[derive(Debug, Clone)]
pub struct AnalogReading {
    pub name: String,
    pub addr: u16,
    pub val: u16,
}

#[derive(Debug, Clone)]
pub struct RegisterDesc {
    pub addr: u16,
    pub label: String,
    pub is_bitmap: bool,
}

pub type RegisterMap = BTreeMap<u16, u16>;

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub tick: u64,
    pub is_preview: bool,
    /// 单调采样时刻（ms）：实时模式取自单调时钟，回放模式直接取 `.psrec` 录制偏移 `t`。
    pub sample_ms: u64,
    pub timestamp: String,
    pub running: Option<bool>,
    pub registers: RegisterMap,
    pub prev_registers: RegisterMap,
    pub reg_descs: Vec<RegisterDesc>,
    pub analogs: Vec<AnalogReading>,
    pub groups: Vec<GroupSnapshot>,
    pub anomalies: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Info,
    Poppet,
    Pulse,
    Anomaly,
}

#[derive(Debug, Clone)]
pub struct ChangeEvent {
    pub timestamp: String,
    pub kind: EventKind,
    pub addr: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialDataBits {
    Seven,
    Eight,
}

impl SerialDataBits {
    pub fn short(self) -> &'static str {
        match self {
            Self::Seven => "7",
            Self::Eight => "8",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialParity {
    None,
    Even,
    Odd,
}

impl SerialParity {
    pub fn short(self) -> &'static str {
        match self {
            Self::None => "N",
            Self::Even => "E",
            Self::Odd => "O",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无校验(N)",
            Self::Even => "偶校验(E)",
            Self::Odd => "奇校验(O)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SerialStopBits {
    One,
    Two,
}

impl SerialStopBits {
    pub fn short(self) -> &'static str {
        match self {
            Self::One => "1",
            Self::Two => "2",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceConfig {
    Disconnected,
    ModbusTcp {
        host: String,
        port: u16,
        slave_id: u8,
        poll_ms: u64,
        timeout_ms: u64,
    },
    ModbusRtu {
        port_name: String,
        baud_rate: u32,
        data_bits: SerialDataBits,
        parity: SerialParity,
        stop_bits: SerialStopBits,
        slave_id: u8,
        poll_ms: u64,
        timeout_ms: u64,
    },
}

impl SourceConfig {
    pub fn is_connected_target(&self) -> bool {
        !matches!(self, Self::Disconnected)
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Disconnected => "未连接".into(),
            Self::ModbusTcp {
                host,
                port,
                slave_id,
                poll_ms,
                ..
            } => format!("TCP {}:{} [ID={}] {}ms", host, port, slave_id, poll_ms),
            Self::ModbusRtu {
                port_name,
                baud_rate,
                data_bits,
                parity,
                stop_bits,
                slave_id,
                poll_ms,
                ..
            } => format!(
                "RTU {} @{}-{}{}{} [ID={}] {}ms",
                port_name,
                baud_rate,
                data_bits.short(),
                parity.short(),
                stop_bits.short(),
                slave_id,
                poll_ms
            ),
        }
    }
}
