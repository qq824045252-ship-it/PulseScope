use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use crate::excel::parse_address_cell;

/// 解析并校验 40001-based Holding Register 地址（拒绝 < 40001 的 0-based 偏移写法）。
///
/// 底层 FC03 读取以 `addr - 40001` 作为 PDU 偏移，若用户按 0-based 填写（如 20:0 / 13），
/// 会被饱和截断为偏移 0 而错读 40001，因此这里直接报错并提示正确写法。
/// 去除寄存器号中的位后缀（如 `40028:0` → `40028`），保留纯 Holding Register 地址。
pub fn strip_bit_suffix(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split([':', '.'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn sanitize_lane_name_for_mode(name: &mut String, idx: usize, mode: CleaningMode) {
    if mode == CleaningMode::Online && (name.trim().is_empty() || name.contains("提升阀")) {
        *name = lane_default_name(idx);
    }
}

fn parse_hr_address(raw: &str, label: &str) -> Result<(u16, Option<u8>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{}地址未填写（请点击输入框填写 40001+ 寄存器号）", label);
    }
    let (addr, bit) = parse_address_cell(trimmed)
        .ok_or_else(|| anyhow::anyhow!("{}地址无效: {}（示例 40020 / 40015）", label, trimmed))?;
    if addr < 40001 {
        bail!(
            "{}地址 {} 小于 40001：请填写 40001-based 的 Holding Register 地址（如 40020 / 40015），不要填 0-based 偏移",
            label,
            addr
        );
    }
    Ok((addr, bit))
}
use crate::model::{
    AnalogChannel, BitBinding, BmsPointTable, ChamberSource, GroupOption, GroupSpec, IndexBinding,
    ParsedRowInfo, PoppetPolarity, PulseSource, ViewSpec,
};

/// 清灰工艺模式（由人显式选择，软件不靠通用点表自动猜测）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleaningMode {
    /// 离线喷吹：必有提升阀动作信号，可选状态限位信号
    Offline,
    /// 在线喷吹：箱体号 + 脉冲阀（或独立阀位），关闭提升阀联锁告警
    Online,
}

impl CleaningMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Offline => "离线除尘器",
            Self::Online => "在线除尘器",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Online => "online",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "offline" => Some(Self::Offline),
            "online" => Some(Self::Online),
            _ => None,
        }
    }
}

/// 提升阀动作信号形态（Bool）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoppetActionKind {
    /// 单点 Bool（每箱 1 bit）
    SingleBit,
    /// 双点 Bool（每箱得电 + 失电 2 bit）
    DualBit,
}

impl PoppetActionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::SingleBit => "单点 Bool",
            Self::DualBit => "双点 Bool (得/失电)",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::SingleBit => "single",
            Self::DualBit => "dual",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "single" => Some(Self::SingleBit),
            "dual" => Some(Self::DualBit),
            _ => None,
        }
    }
}

/// 提升阀状态信号形态（限位 Bool，可选）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoppetStatusKind {
    /// 无状态限位信号
    None,
    /// 仅关到位单限位 Bool
    SingleCloseLimit,
    /// 开到位 + 关到位双限位 Bool
    DualLimit,
}

impl PoppetStatusKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "无状态限位",
            Self::SingleCloseLimit => "单限位 (关到位)",
            Self::DualLimit => "双限位 (开/关到位)",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SingleCloseLimit => "single_close",
            Self::DualLimit => "dual",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "single_close" => Some(Self::SingleCloseLimit),
            "dual" => Some(Self::DualLimit),
            _ => None,
        }
    }
}

/// 在线模式下的箱体号信号形态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChamberSignalKind {
    /// 箱体号 Int 寄存器（常用）
    IntIndex,
    /// 箱体号 Bool 位图
    Bitmap,
    /// 无独立箱体号（仅独立阀位矩阵可用）
    None,
}

impl ChamberSignalKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::IntIndex => "箱体号 Int",
            Self::Bitmap => "箱体号 Bool",
            Self::None => "无箱体号",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::IntIndex => "int",
            Self::Bitmap => "bitmap",
            Self::None => "none",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "int" => Some(Self::IntIndex),
            "bitmap" => Some(Self::Bitmap),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// 脉冲阀喷吹信号形态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseSignalKind {
    /// 脉冲阀号 Int 寄存器
    IntIndex,
    /// 共用阀号 Bool 位图（常用，N+M）
    SharedBitmap,
    /// 独立阀位 Bool 矩阵（N×M，较少见但保留）
    MatrixBitmap,
}

impl PulseSignalKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::IntIndex => "脉冲阀 Int",
            Self::SharedBitmap => "共用阀号 Bool",
            Self::MatrixBitmap => "独立阀位 Bool",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::IntIndex => "int",
            Self::SharedBitmap => "shared_bitmap",
            Self::MatrixBitmap => "matrix_bitmap",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "int" => Some(Self::IntIndex),
            "shared_bitmap" => Some(Self::SharedBitmap),
            "matrix_bitmap" => Some(Self::MatrixBitmap),
            _ => None,
        }
    }
}

/// 可按单点覆写寄存器号的位图信号槽位类型（用于点表抽屉逐点手写/改号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PointSlotKind {
    PoppetOn,
    PoppetOff,
    PoppetOpen,
    PoppetClose,
    Chamber,
    Pulse,
}

/// 单路清灰配置（单路 = 1 项，双路 = 2 项，多路 = 3..8 项）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardLaneConfig {
    pub name: String,
    pub mode: CleaningMode,
    pub chamber_count: String,
    pub valve_count: String,
    // 离线：提升阀动作与状态
    pub poppet_action_kind: PoppetActionKind,
    pub poppet_polarity: PoppetPolarity,
    pub poppet_on_addr: String,
    pub poppet_off_addr: String,
    pub poppet_status_kind: PoppetStatusKind,
    pub poppet_open_addr: String,
    pub poppet_close_addr: String,
    pub mismatch_timeout_ms: String,
    // 在线：箱体号
    pub chamber_kind: ChamberSignalKind,
    pub chamber_addr: String,
    // 共用：脉冲阀
    pub pulse_kind: PulseSignalKind,
    pub pulse_addr: String,
    // 逐点手动覆写（1-based 编号 → 如 "40025:0"），支持不导入通用表时手写任意非连续寄存器号
    pub poppet_on_overrides: BTreeMap<u16, String>,
    pub poppet_off_overrides: BTreeMap<u16, String>,
    pub poppet_open_overrides: BTreeMap<u16, String>,
    pub poppet_close_overrides: BTreeMap<u16, String>,
    pub chamber_overrides: BTreeMap<u16, String>,
    pub pulse_overrides: BTreeMap<u16, String>,
}

impl WizardLaneConfig {
    pub fn new_lane(index: usize, mode: CleaningMode) -> Self {
        let name = lane_default_name(index);
        let (chamber_count, valve_count, pulse_kind) = match mode {
            CleaningMode::Offline => ("12".into(), "13".into(), PulseSignalKind::SharedBitmap),
            CleaningMode::Online => ("12".into(), "13".into(), PulseSignalKind::IntIndex),
        };
        Self {
            name,
            mode,
            chamber_count,
            valve_count,
            poppet_action_kind: PoppetActionKind::DualBit,
            poppet_polarity: PoppetPolarity::EnergizeToClose,
            poppet_on_addr: String::new(),
            poppet_off_addr: String::new(),
            poppet_status_kind: PoppetStatusKind::None,
            poppet_open_addr: String::new(),
            poppet_close_addr: String::new(),
            mismatch_timeout_ms: "3000".into(),
            chamber_kind: ChamberSignalKind::IntIndex,
            chamber_addr: String::new(),
            pulse_kind,
            pulse_addr: String::new(),
            poppet_on_overrides: BTreeMap::new(),
            poppet_off_overrides: BTreeMap::new(),
            poppet_open_overrides: BTreeMap::new(),
            poppet_close_overrides: BTreeMap::new(),
            chamber_overrides: BTreeMap::new(),
            pulse_overrides: BTreeMap::new(),
        }
    }

    pub fn overrides_for(&self, kind: PointSlotKind) -> &BTreeMap<u16, String> {
        match kind {
            PointSlotKind::PoppetOn => &self.poppet_on_overrides,
            PointSlotKind::PoppetOff => &self.poppet_off_overrides,
            PointSlotKind::PoppetOpen => &self.poppet_open_overrides,
            PointSlotKind::PoppetClose => &self.poppet_close_overrides,
            PointSlotKind::Chamber => &self.chamber_overrides,
            PointSlotKind::Pulse => &self.pulse_overrides,
        }
    }

    pub fn overrides_for_mut(&mut self, kind: PointSlotKind) -> &mut BTreeMap<u16, String> {
        match kind {
            PointSlotKind::PoppetOn => &mut self.poppet_on_overrides,
            PointSlotKind::PoppetOff => &mut self.poppet_off_overrides,
            PointSlotKind::PoppetOpen => &mut self.poppet_open_overrides,
            PointSlotKind::PoppetClose => &mut self.poppet_close_overrides,
            PointSlotKind::Chamber => &mut self.chamber_overrides,
            PointSlotKind::Pulse => &mut self.pulse_overrides,
        }
    }

    pub fn start_addr_for(&self, kind: PointSlotKind) -> &str {
        match kind {
            PointSlotKind::PoppetOn => &self.poppet_on_addr,
            PointSlotKind::PoppetOff => &self.poppet_off_addr,
            PointSlotKind::PoppetOpen => &self.poppet_open_addr,
            PointSlotKind::PoppetClose => &self.poppet_close_addr,
            PointSlotKind::Chamber => &self.chamber_addr,
            PointSlotKind::Pulse => &self.pulse_addr,
        }
    }

    /// 清理所有寄存器起址中的 `:bit` 后标（无论 Int 还是 Bool 均只保留纯寄存器号）。
    pub fn sanitize_addrs(&mut self) {
        self.poppet_on_addr = strip_bit_suffix(&self.poppet_on_addr);
        self.poppet_off_addr = strip_bit_suffix(&self.poppet_off_addr);
        self.poppet_open_addr = strip_bit_suffix(&self.poppet_open_addr);
        self.poppet_close_addr = strip_bit_suffix(&self.poppet_close_addr);
        self.chamber_addr = strip_bit_suffix(&self.chamber_addr);
        self.pulse_addr = strip_bit_suffix(&self.pulse_addr);
    }

    /// 引导定型完成后清理残留名称（如在线模式下残留「提升阀」）与 `:bit` 后标。
    pub fn sanitize_for_locked_structure(&mut self, idx: usize) {
        sanitize_lane_name_for_mode(&mut self.name, idx, self.mode);
        self.sanitize_addrs();
        self.prune_overrides();
    }

    /// 计算第 `idx_1based` 个位图点位的有效寄存器地址：优先单点手写覆写，其次按起始地址顺排（不带 `:0` 后标）。
    pub fn effective_point_addr(&self, kind: PointSlotKind, idx_1based: u16) -> String {
        if let Some(ov) = self.overrides_for(kind).get(&idx_1based) {
            if !ov.trim().is_empty() {
                return strip_bit_suffix(ov);
            }
        }
        let start = self.start_addr_for(kind).trim();
        if let Some((base, bit)) = parse_address_cell(start) {
            if base >= 40001 && idx_1based >= 1 {
                let (addr, _b) = bitmap_at(base, bit.unwrap_or(0), idx_1based - 1);
                return addr.to_string();
            }
        }
        String::new()
    }

    pub fn prune_overrides(&mut self) {
        let ch = self.chamber_count.trim().parse::<u16>().unwrap_or(64).clamp(1, 64);
        let vl = self.valve_count.trim().parse::<u16>().unwrap_or(64).clamp(1, 64);
        self.poppet_on_overrides.retain(|&k, _| k >= 1 && k <= ch);
        self.poppet_off_overrides.retain(|&k, _| k >= 1 && k <= ch);
        self.poppet_open_overrides.retain(|&k, _| k >= 1 && k <= ch);
        self.poppet_close_overrides.retain(|&k, _| k >= 1 && k <= ch);
        self.chamber_overrides.retain(|&k, _| k >= 1 && k <= ch);
        let max_pulse = match self.pulse_kind {
            PulseSignalKind::MatrixBitmap => ch.saturating_mul(vl),
            _ => vl,
        };
        self.pulse_overrides.retain(|&k, _| k >= 1 && k <= max_pulse);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardAnalogItem {
    pub name: String,
    pub addr: String,
    pub enabled: bool,
}

/// 方案 B 三步紧凑引导配置档案
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WizardProfile {
    /// 除尘器完整名称（引导必填，用于项目目录归档与点表/录制/AI 导出命名）
    pub baghouse_name: String,
    pub lanes: Vec<WizardLaneConfig>,
    /// 多路时默认各路采用相同在线/离线模式，取消勾选后每路独立
    pub uniform_mode: bool,
    pub analogs: Vec<WizardAnalogItem>,
}

impl Default for WizardProfile {
    fn default() -> Self {
        Self::default_single()
    }
}

pub fn lane_default_name(index: usize) -> String {
    let letter = (b'A' + (index.min(25) as u8)) as char;
    format!("{} 路", letter)
}

fn default_analogs() -> Vec<WizardAnalogItem> {
    vec![
        WizardAnalogItem { name: "粉尘".into(), addr: String::new(), enabled: true },
        WizardAnalogItem { name: "静电".into(), addr: String::new(), enabled: true },
        WizardAnalogItem { name: "压力 1".into(), addr: String::new(), enabled: true },
        WizardAnalogItem { name: "压力 2".into(), addr: String::new(), enabled: false },
        WizardAnalogItem { name: "压力 3".into(), addr: String::new(), enabled: false },
        WizardAnalogItem { name: "压力 4".into(), addr: String::new(), enabled: false },
    ]
}

fn bitmap_first_addr_and_len(map: &BTreeMap<u16, BitBinding>) -> Option<(String, u16)> {
    let (&min_k, first) = map.iter().next()?;
    let max_k = *map.keys().max()?;
    Some((first.addr.to_string(), max_k.saturating_sub(min_k) + 1))
}

impl WizardProfile {
    pub fn default_single() -> Self {
        Self {
            baghouse_name: String::new(),
            lanes: vec![WizardLaneConfig::new_lane(0, CleaningMode::Offline)],
            uniform_mode: true,
            analogs: default_analogs(),
        }
    }

    /// 校验除尘器完整名称是否已填写（引导必填）
    pub fn validate_baghouse_name(&self) -> Result<String> {
        let name = self.baghouse_name.trim();
        if name.is_empty() {
            bail!("请先填写除尘器完整名称（用于建立项目目录与归档录制/导出）");
        }
        Ok(name.to_string())
    }

    /// 调整路数（1 = 单路，2 = 双路，3..=8 = 多路）
    pub fn set_lane_count(&mut self, count: usize) {
        let target = count.clamp(1, 8);
        let base_mode = self
            .lanes
            .first()
            .map(|l| l.mode)
            .unwrap_or(CleaningMode::Offline);
        while self.lanes.len() < target {
            let idx = self.lanes.len();
            self.lanes.push(WizardLaneConfig::new_lane(idx, base_mode));
        }
        self.lanes.truncate(target);
        if target == 1 {
            self.uniform_mode = true;
        }
    }

    pub fn set_all_lanes_mode(&mut self, mode: CleaningMode) {
        for (idx, lane) in self.lanes.iter_mut().enumerate() {
            lane.mode = mode;
            sanitize_lane_name_for_mode(&mut lane.name, idx, mode);
            if lane.pulse_addr.trim().is_empty() {
                lane.pulse_kind = match mode {
                    CleaningMode::Offline => PulseSignalKind::SharedBitmap,
                    CleaningMode::Online => PulseSignalKind::IntIndex,
                };
            }
            lane.sanitize_addrs();
        }
    }

    /// 单独切换某一路的离线/在线模式；地址为空时联动切换默认脉冲类型（与 set_all_lanes_mode 一致）。
    pub fn set_lane_mode(&mut self, idx: usize, mode: CleaningMode) {
        if let Some(lane) = self.lanes.get_mut(idx) {
            lane.mode = mode;
            sanitize_lane_name_for_mode(&mut lane.name, idx, mode);
            if lane.pulse_addr.trim().is_empty() {
                lane.pulse_kind = match mode {
                    CleaningMode::Offline => PulseSignalKind::SharedBitmap,
                    CleaningMode::Online => PulseSignalKind::IntIndex,
                };
            }
            lane.sanitize_addrs();
        }
    }

    /// 从当前生效的点表反向回填引导配置（修改已有配置时直接打开向导即可）。
    /// 点表为空或没有分组时返回 `None`。
    pub fn from_point_table(table: &BmsPointTable) -> Option<Self> {
        let groups: Vec<&GroupSpec> = table
            .views
            .first()
            .map(|v| v.groups.iter().collect())
            .unwrap_or_default();
        if groups.is_empty() {
            return None;
        }
        let mut lanes = Vec::with_capacity(groups.len());
        for (idx, g) in groups.iter().enumerate() {
            let short = g
                .name
                .split('·')
                .next()
                .unwrap_or(&g.name)
                .trim()
                .trim_end_matches("(离线)")
                .trim_end_matches("(在线)")
                .trim();
            let mut lane = WizardLaneConfig::new_lane(idx, CleaningMode::Offline);
            if !short.is_empty() {
                lane.name = short.to_string();
            }
            lane.chamber_count = g.chamber_count.to_string();
            lane.valve_count = g.valve_count.to_string();
            lane.poppet_polarity = g.poppet_polarity;
            lane.mismatch_timeout_ms = if g.mismatch_timeout_ms > 0 {
                g.mismatch_timeout_ms.to_string()
            } else {
                "3000".into()
            };
            match &g.chamber_source {
                ChamberSource::PoppetBitmap {
                    coil_on,
                    coil_off,
                    limit_open,
                    limit_close,
                    ..
                } => {
                    lane.mode = CleaningMode::Offline;
                    if let Some((addr, _)) = bitmap_first_addr_and_len(coil_on) {
                        lane.poppet_on_overrides = extract_non_contiguous_overrides(&addr, coil_on);
                        lane.poppet_on_addr = addr;
                    }
                    if let Some((addr, _)) = bitmap_first_addr_and_len(coil_off) {
                        lane.poppet_off_overrides =
                            extract_non_contiguous_overrides(&addr, coil_off);
                        lane.poppet_off_addr = addr;
                        lane.poppet_action_kind = PoppetActionKind::DualBit;
                    } else {
                        lane.poppet_action_kind = PoppetActionKind::SingleBit;
                    }
                    if let Some((addr, _)) = bitmap_first_addr_and_len(limit_open) {
                        lane.poppet_open_overrides =
                            extract_non_contiguous_overrides(&addr, limit_open);
                        lane.poppet_open_addr = addr;
                    }
                    if let Some((addr, _)) = bitmap_first_addr_and_len(limit_close) {
                        lane.poppet_close_overrides =
                            extract_non_contiguous_overrides(&addr, limit_close);
                        lane.poppet_close_addr = addr;
                    }
                    if !limit_open.is_empty() && !limit_close.is_empty() {
                        lane.poppet_status_kind = PoppetStatusKind::DualLimit;
                    } else if !limit_close.is_empty() {
                        lane.poppet_status_kind = PoppetStatusKind::SingleCloseLimit;
                    } else {
                        lane.poppet_status_kind = PoppetStatusKind::None;
                    }
                }
                ChamberSource::OnlineIndex(ci) => {
                    lane.mode = CleaningMode::Online;
                    lane.chamber_kind = ChamberSignalKind::IntIndex;
                    lane.chamber_addr = ci.addr.to_string();
                }
                ChamberSource::OnlineBitmap(map) => {
                    lane.mode = CleaningMode::Online;
                    if map.is_empty() {
                        lane.chamber_kind = ChamberSignalKind::None;
                    } else {
                        lane.chamber_kind = ChamberSignalKind::Bitmap;
                        if let Some((addr, _)) = bitmap_first_addr_and_len(map) {
                            lane.chamber_overrides = extract_non_contiguous_overrides(&addr, map);
                            lane.chamber_addr = addr;
                        }
                    }
                }
            }
            match &g.pulse_source {
                PulseSource::SharedIndex(pi) => {
                    lane.pulse_kind = PulseSignalKind::IntIndex;
                    lane.pulse_addr = pi.addr.to_string();
                }
                PulseSource::SharedBitmap(map) => {
                    lane.pulse_kind = PulseSignalKind::SharedBitmap;
                    if let Some((addr, _)) = bitmap_first_addr_and_len(map) {
                        lane.pulse_overrides = extract_non_contiguous_overrides(&addr, map);
                        lane.pulse_addr = addr;
                    }
                }
                PulseSource::MatrixBitmap(map) => {
                    lane.pulse_kind = PulseSignalKind::MatrixBitmap;
                    if let Some((&(_, _), first)) = map.iter().next() {
                        lane.pulse_addr = first.addr.to_string();
                    }
                }
                PulseSource::None => {}
            }
            sanitize_lane_name_for_mode(&mut lane.name, idx, lane.mode);
            lane.sanitize_addrs();
            lanes.push(lane);
        }
        let uniform_mode = lanes.windows(2).all(|w| w[0].mode == w[1].mode);
        let analogs = if table.analogs.is_empty() {
            default_analogs()
        } else {
            table
                .analogs
                .iter()
                .map(|a| WizardAnalogItem {
                    name: a.name.clone(),
                    addr: a.addr.to_string(),
                    enabled: table.enabled_analogs.contains(&a.addr),
                })
                .collect()
        };
        let raw_name = table.source_name.trim();
        let baghouse_name = if raw_name.is_empty()
            || raw_name.starts_with("引导配置")
            || raw_name.starts_with("已定型草稿")
        {
            String::new()
        } else {
            raw_name
                .strip_suffix(".xlsx")
                .or_else(|| raw_name.strip_suffix(".xls"))
                .unwrap_or(raw_name)
                .to_string()
        };
        Some(Self {
            baghouse_name,
            lanes,
            uniform_mode,
            analogs,
        })
    }

    /// 仅从通用点表地址字典预填候选地址与模拟量，绝不替人自动切换离线/在线模式。
    pub fn prefill_from_dictionary(&mut self, dict: &BmsPointTable) {
        // 1. 预填模拟量
        if !dict.analogs.is_empty() {
            self.analogs = dict
                .analogs
                .iter()
                .map(|a| WizardAnalogItem {
                    name: a.name.clone(),
                    addr: a.addr.to_string(),
                    enabled: true,
                })
                .collect();
        }

        // 2. 按各路当前已选模式与信号类型预填对应候选地址
        for (idx, lane) in self.lanes.iter_mut().enumerate() {
            match lane.mode {
                CleaningMode::Offline => {
                    if idx == 0 {
                        if let Some((addr, len)) = bitmap_first_addr_and_len(&dict.poppet_coil_on) {
                            lane.poppet_on_addr = addr;
                            lane.chamber_count = len.to_string();
                        }
                        if let Some((addr, _)) = bitmap_first_addr_and_len(&dict.poppet_coil_off) {
                            lane.poppet_off_addr = addr;
                            lane.poppet_action_kind = PoppetActionKind::DualBit;
                        } else if !dict.poppet_coil_on.is_empty() {
                            lane.poppet_action_kind = PoppetActionKind::SingleBit;
                        }
                        if let Some((addr, _)) = bitmap_first_addr_and_len(&dict.poppet_limit_open) {
                            lane.poppet_open_addr = addr;
                        }
                        if let Some((addr, _)) = bitmap_first_addr_and_len(&dict.poppet_limit_close) {
                            lane.poppet_close_addr = addr;
                        }
                        if !dict.poppet_limit_open.is_empty() && !dict.poppet_limit_close.is_empty()
                        {
                            lane.poppet_status_kind = PoppetStatusKind::DualLimit;
                        } else if !dict.poppet_limit_close.is_empty() {
                            lane.poppet_status_kind = PoppetStatusKind::SingleCloseLimit;
                        }
                    }
                    prefill_pulse(lane, idx, dict);
                }
                CleaningMode::Online => {
                    match lane.chamber_kind {
                        ChamberSignalKind::IntIndex => {
                            let ch_idx = if idx == 0 {
                                dict.chamber_a_idx.as_ref()
                            } else if idx == 1 {
                                dict.chamber_b_idx.as_ref()
                            } else {
                                None
                            };
                            if let Some(ci) = ch_idx {
                                lane.chamber_addr = ci.addr.to_string();
                                lane.chamber_count = ci.max_val.to_string();
                            }
                        }
                        ChamberSignalKind::Bitmap => {
                            let map = if idx == 0 {
                                &dict.left_ch_bitmap
                            } else if idx == 1 {
                                &dict.right_ch_bitmap
                            } else {
                                &dict.left_ch_bitmap
                            };
                            if let Some((addr, len)) = bitmap_first_addr_and_len(map) {
                                lane.chamber_addr = addr;
                                lane.chamber_count = len.to_string();
                            }
                        }
                        ChamberSignalKind::None => {}
                    }
                    prefill_pulse(lane, idx, dict);
                }
            }
            lane.sanitize_for_locked_structure(idx);
        }
    }

    /// 仅校验引导阶段定型的架构与信号类型（允许寄存器号全部留空，便于引导结束后在「点表」中手写）。
    pub fn validate_structure(&self) -> Result<()> {
        if self.lanes.is_empty() {
            bail!("至少需要配置 1 路清灰通道");
        }
        for (idx, lane) in self.lanes.iter().enumerate() {
            let lane_name = if lane.name.trim().is_empty() {
                lane_default_name(idx)
            } else {
                lane.name.trim().to_string()
            };
            let _ = parse_u16_range(&lane.chamber_count, &format!("{} 箱数", lane_name), 1, 64)?;
            let _ = parse_u16_range(&lane.valve_count, &format!("{} 阀数", lane_name), 1, 64)?;
            if lane.mode == CleaningMode::Online
                && lane.chamber_kind == ChamberSignalKind::None
                && lane.pulse_kind != PulseSignalKind::MatrixBitmap
            {
                bail!(
                    "{} 选择「无箱体号」时，脉冲阀必须为「独立阀位 Bool」",
                    lane_name
                );
            }
        }
        Ok(())
    }

    /// 仅根据已定型的路数/模式/规模生成结构预览点表（不要求寄存器号已填完，不用于实际 FC03 轮询）。
    /// 用于引导定型完成后立即将主界面切换到目标在线/离线结构，彻底清除旧模板的残留画面。
    pub fn to_preview_point_table(&self) -> BmsPointTable {
        let mut table = BmsPointTable {
            source_name: if !self.baghouse_name.trim().is_empty() {
                self.baghouse_name.trim().to_string()
            } else {
                match self.lanes.len() {
                    1 => "已定型草稿 · 单路".into(),
                    2 => "已定型草稿 · 双路".into(),
                    n => format!("已定型草稿 · {}路", n),
                }
            },
            ..Default::default()
        };
        for a in &self.analogs {
            if !a.enabled {
                continue;
            }
            if let Some((addr, None)) = parse_address_cell(a.addr.trim()) {
                if addr >= 40001 {
                    let name = if a.name.trim().is_empty() {
                        format!("模拟量 {}", addr)
                    } else {
                        a.name.trim().to_string()
                    };
                    table.analogs.push(AnalogChannel {
                        name,
                        addr,
                        note: "工艺模拟量".into(),
                    });
                    table.enabled_analogs.insert(addr);
                }
            }
        }
        let mut groups = Vec::with_capacity(self.lanes.len());
        let mut group_options = Vec::with_capacity(self.lanes.len());
        let mut enabled_groups = BTreeSet::new();
        for (idx, lane) in self.lanes.iter().enumerate() {
            let mut lane_name = if lane.name.trim().is_empty() {
                lane_default_name(idx)
            } else {
                lane.name.trim().to_string()
            };
            sanitize_lane_name_for_mode(&mut lane_name, idx, lane.mode);
            let n_ch = lane
                .chamber_count
                .trim()
                .parse::<u16>()
                .unwrap_or(12)
                .clamp(1, 64);
            let n_vl = lane
                .valve_count
                .trim()
                .parse::<u16>()
                .unwrap_or(13)
                .clamp(1, 64);
            let key = format!("lane-{}", idx + 1);
            let (chamber_source, display_name) = match lane.mode {
                CleaningMode::Offline => (
                    ChamberSource::PoppetBitmap {
                        coil_on: BTreeMap::new(),
                        coil_off: BTreeMap::new(),
                        limit_open: BTreeMap::new(),
                        limit_close: BTreeMap::new(),
                        cmd_down: BTreeMap::new(),
                        cmd_up: BTreeMap::new(),
                    },
                    format!("{} (离线) · {}箱×{}阀", lane_name, n_ch, n_vl),
                ),
                CleaningMode::Online => {
                    let src = match lane.chamber_kind {
                        ChamberSignalKind::IntIndex => ChamberSource::OnlineIndex(IndexBinding {
                            addr: 0,
                            max_val: n_ch,
                            base: 1,
                        }),
                        ChamberSignalKind::Bitmap | ChamberSignalKind::None => {
                            ChamberSource::OnlineBitmap(BTreeMap::new())
                        }
                    };
                    (src, format!("{} (在线) · {}箱×{}阀", lane_name, n_ch, n_vl))
                }
            };
            let pulse_source = match lane.pulse_kind {
                PulseSignalKind::IntIndex => PulseSource::SharedIndex(IndexBinding {
                    addr: 0,
                    max_val: n_vl,
                    base: 1,
                }),
                PulseSignalKind::SharedBitmap => PulseSource::SharedBitmap(BTreeMap::new()),
                PulseSignalKind::MatrixBitmap => PulseSource::MatrixBitmap(BTreeMap::new()),
            };
            let group = GroupSpec {
                name: display_name,
                chamber_count: n_ch,
                valve_count: n_vl,
                chamber_source,
                pulse_source,
                poppet_polarity: lane.poppet_polarity,
                mismatch_timeout_ms: 3000,
            };
            table.effective_rows.push(ParsedRowInfo {
                desc: group.name.clone(),
                tag: "已定型待填地址".into(),
                addr_str: String::new(),
                is_bitmap: false,
                note: String::new(),
            });
            enabled_groups.insert(key.clone());
            group_options.push(GroupOption {
                key,
                group: group.clone(),
            });
            groups.push(group);
        }
        table.views.push(ViewSpec {
            id: "wizard".into(),
            label: "实时监控".into(),
            groups,
        });
        table.group_options = group_options;
        table.enabled_groups = enabled_groups;
        table
    }

    /// 校验并生成可直接交由 `poller` / `decoder` / `history` 运行的 [`BmsPointTable`]，
    /// 同时返回全局默认的离线动作-限位不一致超时宽限（ms）。
    /// 每路自己的宽限保存在 `GroupSpec::mismatch_timeout_ms`，互不覆盖。
    pub fn to_point_table(&self, dict: Option<&BmsPointTable>) -> Result<(BmsPointTable, u64)> {
        if self.lanes.is_empty() {
            bail!("至少需要配置 1 路清灰通道");
        }

        let mut table = BmsPointTable {
            source_name: if !self.baghouse_name.trim().is_empty() {
                self.baghouse_name.trim().to_string()
            } else {
                match self.lanes.len() {
                    1 => "引导配置 · 单路".into(),
                    2 => "引导配置 · 双路".into(),
                    n => format!("引导配置 · {}路", n),
                }
            },
            ..Default::default()
        };
        if let Some(d) = dict {
            table.status_bits = d.status_bits.clone();
            for sb in &d.status_bits {
                table.effective_rows.push(ParsedRowInfo {
                    desc: sb.desc.clone(),
                    tag: "除尘器状态".into(),
                    addr_str: format!("{}:{}", sb.addr, sb.bit),
                    is_bitmap: true,
                    note: String::new(),
                });
            }
        }

        // 1. 工艺模拟量
        for a in &self.analogs {
            if !a.enabled || a.addr.trim().is_empty() {
                continue;
            }
            let raw_name = a.name.trim();
            let (addr, bit) = parse_hr_address(
                a.addr.trim(),
                &format!("模拟量「{}」", if raw_name.is_empty() { "未命名" } else { raw_name }),
            )?;
            if bit.is_some() {
                bail!("模拟量「{}」应为 Int 寄存器地址: {}", a.name, a.addr);
            }
            let display_name = if raw_name.is_empty() {
                format!("模拟量 {}", addr)
            } else {
                raw_name.to_string()
            };
            table.analogs.push(AnalogChannel {
                name: display_name.clone(),
                addr,
                note: "工艺模拟量".into(),
            });
            table.enabled_analogs.insert(addr);
            table.effective_rows.push(ParsedRowInfo {
                desc: display_name,
                tag: "工艺模拟量".into(),
                addr_str: addr.to_string(),
                is_bitmap: false,
                note: "工艺模拟量".into(),
            });
        }

        let mut groups = Vec::with_capacity(self.lanes.len());
        let mut group_options = Vec::with_capacity(self.lanes.len());
        let mut enabled_groups = BTreeSet::new();
        let mut enabled_signals = BTreeSet::new();
        let mut mismatch_timeout_ms: u64 = 3000;

        for (idx, lane) in self.lanes.iter().enumerate() {
            let lane_name = if lane.name.trim().is_empty() {
                lane_default_name(idx)
            } else {
                lane.name.trim().to_string()
            };
            let key = format!("lane-{}", idx + 1);
            let n_ch = parse_u16_range(&lane.chamber_count, &format!("{} 箱数", lane_name), 1, 64)?;
            let n_vl = parse_u16_range(&lane.valve_count, &format!("{} 阀数", lane_name), 1, 64)?;
            let lane_mismatch_ms = lane
                .mismatch_timeout_ms
                .trim()
                .parse::<u64>()
                .map(|ms| ms.max(200))
                .unwrap_or(3000);
            if idx == 0 {
                mismatch_timeout_ms = lane_mismatch_ms;
            }

            let lane_total = self.lanes.len();
            let pulse_source = build_pulse_source(
                &lane_name,
                idx,
                lane_total,
                lane.pulse_kind,
                &lane.pulse_addr,
                &lane.pulse_overrides,
                n_ch,
                n_vl,
                dict,
                &mut table,
            )?;

            let (chamber_source, display_name) = match lane.mode {
                CleaningMode::Offline => {
                    let coil_on = build_bitmap_from_addr(
                        &format!("{} 提升阀得电/动作", lane_name),
                        &lane.poppet_on_addr,
                        &lane.poppet_on_overrides,
                        n_ch,
                        dict.map(|d| &d.poppet_coil_on),
                        &mut table,
                        "提升阀动作(得电)",
                    )?;
                    let coil_off = match lane.poppet_action_kind {
                        PoppetActionKind::SingleBit => BTreeMap::new(),
                        PoppetActionKind::DualBit => build_bitmap_from_addr(
                            &format!("{} 提升阀失电/动作", lane_name),
                            &lane.poppet_off_addr,
                            &lane.poppet_off_overrides,
                            n_ch,
                            dict.map(|d| &d.poppet_coil_off),
                            &mut table,
                            "提升阀动作(失电)",
                        )?,
                    };
                    let (limit_open, limit_close) = match lane.poppet_status_kind {
                        PoppetStatusKind::None => (BTreeMap::new(), BTreeMap::new()),
                        PoppetStatusKind::SingleCloseLimit => (
                            BTreeMap::new(),
                            build_bitmap_from_addr(
                                &format!("{} 提升阀关到位", lane_name),
                                &lane.poppet_close_addr,
                                &lane.poppet_close_overrides,
                                n_ch,
                                dict.map(|d| &d.poppet_limit_close),
                                &mut table,
                                "提升阀状态(关到位)",
                            )?,
                        ),
                        PoppetStatusKind::DualLimit => (
                            build_bitmap_from_addr(
                                &format!("{} 提升阀开到位", lane_name),
                                &lane.poppet_open_addr,
                                &lane.poppet_open_overrides,
                                n_ch,
                                dict.map(|d| &d.poppet_limit_open),
                                &mut table,
                                "提升阀状态(开到位)",
                            )?,
                            build_bitmap_from_addr(
                                &format!("{} 提升阀关到位", lane_name),
                                &lane.poppet_close_addr,
                                &lane.poppet_close_overrides,
                                n_ch,
                                dict.map(|d| &d.poppet_limit_close),
                                &mut table,
                                "提升阀状态(关到位)",
                            )?,
                        ),
                    };
                    if idx == 0 {
                        table.poppet_polarity = lane.poppet_polarity;
                        table.poppet_coil_on = coil_on.clone();
                        table.poppet_coil_off = coil_off.clone();
                        table.poppet_limit_open = limit_open.clone();
                        table.poppet_limit_close = limit_close.clone();
                    }
                    if !coil_on.is_empty() {
                        enabled_signals.insert(format!("{}:poppet_on", key));
                    }
                    if !coil_off.is_empty() {
                        enabled_signals.insert(format!("{}:poppet_off", key));
                    }
                    (
                        ChamberSource::PoppetBitmap {
                            coil_on,
                            coil_off,
                            limit_open,
                            limit_close,
                            cmd_down: BTreeMap::new(),
                            cmd_up: BTreeMap::new(),
                        },
                        format!("{} (离线) · {}箱×{}阀", lane_name, n_ch, n_vl),
                    )
                }
                CleaningMode::Online => {
                    let src = match lane.chamber_kind {
                        ChamberSignalKind::IntIndex => {
                            let (addr, bit) = parse_hr_address(
                                lane.chamber_addr.trim(),
                                &format!("{} 箱体号 Int ", lane_name),
                            )?;
                            if bit.is_some() {
                                bail!("{} 箱体号为 Int 类型，不应带位号: {}", lane_name, lane.chamber_addr);
                            }
                            let bind = IndexBinding {
                                addr,
                                max_val: n_ch,
                                base: 1,
                            };
                            if idx == 0 {
                                table.chamber_a_idx = Some(bind.clone());
                            } else if idx == 1 {
                                table.chamber_b_idx = Some(bind.clone());
                            }
                            let ch_desc = if lane_total >= 2 && idx == 0 {
                                format!("{} 箱体号A（1～{}）", lane_name, n_ch)
                            } else if idx == 1 {
                                format!("{} 箱体号B（1～{}）", lane_name, n_ch)
                            } else {
                                format!("{} 箱体号（1～{}）", lane_name, n_ch)
                            };
                            table.effective_rows.push(ParsedRowInfo {
                                desc: ch_desc,
                                tag: "箱体号(Int)".into(),
                                addr_str: addr.to_string(),
                                is_bitmap: false,
                                note: String::new(),
                            });
                            ChamberSource::OnlineIndex(bind)
                        }
                        ChamberSignalKind::Bitmap => {
                            let dict_map = dict.map(|d| {
                                if idx == 1 && !d.right_ch_bitmap.is_empty() {
                                    &d.right_ch_bitmap
                                } else {
                                    &d.left_ch_bitmap
                                }
                            });
                            let ch_label = if lane_total >= 2 && idx == 0 {
                                format!("{} 左岸箱体", lane_name)
                            } else if idx == 1 {
                                format!("{} 右岸箱体", lane_name)
                            } else {
                                format!("{} 箱体", lane_name)
                            };
                            let map = build_bitmap_from_addr(
                                &ch_label,
                                &lane.chamber_addr,
                                &lane.chamber_overrides,
                                n_ch,
                                dict_map,
                                &mut table,
                                "箱体号(Bool)",
                            )?;
                            if idx == 0 {
                                table.left_ch_bitmap = map.clone();
                            } else if idx == 1 {
                                table.right_ch_bitmap = map.clone();
                            }
                            ChamberSource::OnlineBitmap(map)
                        }
                        ChamberSignalKind::None => {
                            if lane.pulse_kind != PulseSignalKind::MatrixBitmap {
                                bail!(
                                    "{} 选择「无箱体号」时，脉冲阀必须为「独立阀位 Bool」",
                                    lane_name
                                );
                            }
                            ChamberSource::OnlineBitmap(BTreeMap::new())
                        }
                    };
                    (src, format!("{} (在线) · {}箱×{}阀", lane_name, n_ch, n_vl))
                }
            };

            let spec = GroupSpec {
                name: display_name,
                chamber_count: n_ch,
                valve_count: n_vl,
                poppet_polarity: lane.poppet_polarity,
                mismatch_timeout_ms: if lane.mode == CleaningMode::Offline {
                    lane_mismatch_ms
                } else {
                    0
                },
                chamber_source,
                pulse_source,
            };
            enabled_groups.insert(key.clone());
            group_options.push(GroupOption {
                key,
                group: spec.clone(),
            });
            groups.push(spec);
        }

        let label = match groups.len() {
            1 => "引导视图 · 单路".into(),
            2 => "引导视图 · 双路".into(),
            n => format!("引导视图 · {}路", n),
        };
        table.group_options = group_options;
        table.enabled_groups = enabled_groups;
        table.enabled_signals = enabled_signals;
        table.views = vec![ViewSpec {
            id: "wizard".into(),
            label,
            groups,
        }];
        Ok((table, mismatch_timeout_ms))
    }

    /// 收集当前向导草稿中已填写的全部 40001-based 寄存器地址（供临时只读探测）。
    pub fn draft_addresses(&self) -> Vec<u16> {
        let mut out = Vec::new();
        let push_addr = |raw: &str, out: &mut Vec<u16>| {
            if let Some((addr, _)) = parse_address_cell(raw) {
                if addr >= 40001 {
                    out.push(addr);
                }
            }
        };
        let expand = |raw: &str, count: &str, out: &mut Vec<u16>| {
            if let Some((base, bit)) = parse_address_cell(raw) {
                if base < 40001 {
                    return;
                }
                let n = count.trim().parse::<u16>().unwrap_or(1).clamp(1, 64);
                let base_bit = bit.unwrap_or(0);
                for i in 0..n {
                    let (a, _) = bitmap_at(base, base_bit, i);
                    out.push(a);
                }
            }
        };
        for lane in &self.lanes {
            push_addr(&lane.poppet_on_addr, &mut out);
            push_addr(&lane.poppet_off_addr, &mut out);
            push_addr(&lane.poppet_open_addr, &mut out);
            push_addr(&lane.poppet_close_addr, &mut out);
            push_addr(&lane.chamber_addr, &mut out);
            push_addr(&lane.pulse_addr, &mut out);
            for map in [
                &lane.poppet_on_overrides,
                &lane.poppet_off_overrides,
                &lane.poppet_open_overrides,
                &lane.poppet_close_overrides,
                &lane.chamber_overrides,
                &lane.pulse_overrides,
            ] {
                for raw in map.values() {
                    push_addr(raw, &mut out);
                }
            }
            // Bitmap 起始地址可能跨寄存器（如 24 箱跨 2 个寄存器），按数量展开
            match lane.mode {
                CleaningMode::Offline => {
                    expand(&lane.poppet_on_addr, &lane.chamber_count, &mut out);
                    if lane.poppet_action_kind == PoppetActionKind::DualBit {
                        expand(&lane.poppet_off_addr, &lane.chamber_count, &mut out);
                    }
                    if lane.poppet_status_kind != PoppetStatusKind::None {
                        expand(&lane.poppet_close_addr, &lane.chamber_count, &mut out);
                    }
                    if lane.poppet_status_kind == PoppetStatusKind::DualLimit {
                        expand(&lane.poppet_open_addr, &lane.chamber_count, &mut out);
                    }
                }
                CleaningMode::Online => {
                    if lane.chamber_kind == ChamberSignalKind::Bitmap {
                        expand(&lane.chamber_addr, &lane.chamber_count, &mut out);
                    }
                }
            }
            match lane.pulse_kind {
                PulseSignalKind::SharedBitmap => {
                    expand(&lane.pulse_addr, &lane.valve_count, &mut out);
                }
                PulseSignalKind::MatrixBitmap => {
                    let n = lane
                        .chamber_count
                        .trim()
                        .parse::<u32>()
                        .unwrap_or(1)
                        .clamp(1, 64)
                        * lane
                            .valve_count
                            .trim()
                            .parse::<u32>()
                            .unwrap_or(1)
                            .clamp(1, 64);
                    if let Some((base, bit)) = parse_address_cell(&lane.pulse_addr) {
                        if base >= 40001 {
                            let base_bit = bit.unwrap_or(0);
                            for i in 0..n as u16 {
                                let (a, _) = bitmap_at(base, base_bit, i);
                                out.push(a);
                            }
                        }
                    }
                }
                PulseSignalKind::IntIndex => {}
            }
        }
        for a in &self.analogs {
            if a.enabled {
                push_addr(&a.addr, &mut out);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// 零依赖导出为标准 JSON 文本，便于现场按厂区保存与复用引导方案。
    pub fn to_json(&self) -> String {
        let lanes_json = self
            .lanes
            .iter()
            .map(|l| {
                format!(
                    r#"    {{"name":"{}","mode":"{}","chamber_count":"{}","valve_count":"{}","poppet_action_kind":"{}","poppet_polarity":"{}","poppet_on_addr":"{}","poppet_off_addr":"{}","poppet_status_kind":"{}","poppet_open_addr":"{}","poppet_close_addr":"{}","mismatch_timeout_ms":"{}","chamber_kind":"{}","chamber_addr":"{}","pulse_kind":"{}","pulse_addr":"{}","poppet_on_overrides":"{}","poppet_off_overrides":"{}","poppet_open_overrides":"{}","poppet_close_overrides":"{}","chamber_overrides":"{}","pulse_overrides":"{}"}}"#,
                    esc_json(&l.name),
                    l.mode.as_str(),
                    esc_json(&l.chamber_count),
                    esc_json(&l.valve_count),
                    l.poppet_action_kind.as_str(),
                    polarity_as_str(l.poppet_polarity),
                    esc_json(&l.poppet_on_addr),
                    esc_json(&l.poppet_off_addr),
                    l.poppet_status_kind.as_str(),
                    esc_json(&l.poppet_open_addr),
                    esc_json(&l.poppet_close_addr),
                    esc_json(&l.mismatch_timeout_ms),
                    l.chamber_kind.as_str(),
                    esc_json(&l.chamber_addr),
                    l.pulse_kind.as_str(),
                    esc_json(&l.pulse_addr),
                    esc_json(&encode_overrides(&l.poppet_on_overrides)),
                    esc_json(&encode_overrides(&l.poppet_off_overrides)),
                    esc_json(&encode_overrides(&l.poppet_open_overrides)),
                    esc_json(&encode_overrides(&l.poppet_close_overrides)),
                    esc_json(&encode_overrides(&l.chamber_overrides)),
                    esc_json(&encode_overrides(&l.pulse_overrides)),
                )
            })
            .collect::<Vec<_>>()
            .join(",\n");
        let analogs_json = self
            .analogs
            .iter()
            .map(|a| {
                format!(
                    r#"    {{"name":"{}","addr":"{}","enabled":{}}}"#,
                    esc_json(&a.name),
                    esc_json(&a.addr),
                    a.enabled
                )
            })
            .collect::<Vec<_>>()
            .join(",\n");
        format!(
            "{{\n  \"version\": 1,\n  \"baghouse_name\": \"{}\",\n  \"uniform_mode\": {},\n  \"lanes\": [\n{}\n  ],\n  \"analogs\": [\n{}\n  ]\n}}\n",
            esc_json(&self.baghouse_name),
            self.uniform_mode,
            lanes_json,
            analogs_json
        )
    }

    /// 解析由 `to_json` 导出的引导方案文件。
    pub fn from_json(raw: &str) -> Result<Self> {
        let baghouse_name = extract_str_field(raw, "baghouse_name").unwrap_or_default();
        let uniform_mode = extract_bool_field(raw, "uniform_mode").unwrap_or(true);
        if let Some(ver) = extract_u64_field(raw, "version") {
            if ver != 1 {
                bail!("不支持的配置方案版本: {}（当前仅支持 version 1）", ver);
            }
        }
        let lanes_block = extract_array_block(raw, "lanes")
            .ok_or_else(|| anyhow::anyhow!("配置文件缺少 lanes 字段"))?;
        let mut lanes = Vec::new();
        for obj in split_top_objects(lanes_block) {
            let mode = extract_str_field(obj, "mode")
                .and_then(|s| CleaningMode::from_str(&s))
                .ok_or_else(|| anyhow::anyhow!("lanes 项缺少有效 mode"))?;
            let mut lane = WizardLaneConfig::new_lane(lanes.len(), mode);
            if let Some(v) = extract_str_field(obj, "name") {
                lane.name = v;
            }
            if let Some(v) = extract_str_field(obj, "chamber_count") {
                lane.chamber_count = v;
            }
            if let Some(v) = extract_str_field(obj, "valve_count") {
                lane.valve_count = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_action_kind")
                .and_then(|s| PoppetActionKind::from_str(&s))
            {
                lane.poppet_action_kind = v;
            }
            if let Some(v) =
                extract_str_field(obj, "poppet_polarity").and_then(|s| polarity_from_str(&s))
            {
                lane.poppet_polarity = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_on_addr") {
                lane.poppet_on_addr = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_off_addr") {
                lane.poppet_off_addr = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_status_kind")
                .and_then(|s| PoppetStatusKind::from_str(&s))
            {
                lane.poppet_status_kind = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_open_addr") {
                lane.poppet_open_addr = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_close_addr") {
                lane.poppet_close_addr = v;
            }
            if let Some(v) = extract_str_field(obj, "mismatch_timeout_ms") {
                lane.mismatch_timeout_ms = v;
            }
            if let Some(v) = extract_str_field(obj, "chamber_kind")
                .and_then(|s| ChamberSignalKind::from_str(&s))
            {
                lane.chamber_kind = v;
            }
            if let Some(v) = extract_str_field(obj, "chamber_addr") {
                lane.chamber_addr = v;
            }
            if let Some(v) =
                extract_str_field(obj, "pulse_kind").and_then(|s| PulseSignalKind::from_str(&s))
            {
                lane.pulse_kind = v;
            }
            if let Some(v) = extract_str_field(obj, "pulse_addr") {
                lane.pulse_addr = v;
            }
            if let Some(v) = extract_str_field(obj, "poppet_on_overrides") {
                lane.poppet_on_overrides = decode_overrides(&v);
            }
            if let Some(v) = extract_str_field(obj, "poppet_off_overrides") {
                lane.poppet_off_overrides = decode_overrides(&v);
            }
            if let Some(v) = extract_str_field(obj, "poppet_open_overrides") {
                lane.poppet_open_overrides = decode_overrides(&v);
            }
            if let Some(v) = extract_str_field(obj, "poppet_close_overrides") {
                lane.poppet_close_overrides = decode_overrides(&v);
            }
            if let Some(v) = extract_str_field(obj, "chamber_overrides") {
                lane.chamber_overrides = decode_overrides(&v);
            }
            if let Some(v) = extract_str_field(obj, "pulse_overrides") {
                lane.pulse_overrides = decode_overrides(&v);
            }
            sanitize_lane_name_for_mode(&mut lane.name, lanes.len(), lane.mode);
            lane.sanitize_addrs();
            lanes.push(lane);
        }
        if lanes.is_empty() {
            bail!("配置文件 lanes 为空");
        }

        let mut analogs = Vec::new();
        if let Some(analogs_block) = extract_array_block(raw, "analogs") {
            for obj in split_top_objects(analogs_block) {
                if let Some(name) = extract_str_field(obj, "name") {
                    analogs.push(WizardAnalogItem {
                        name,
                        addr: extract_str_field(obj, "addr").unwrap_or_default(),
                        enabled: extract_bool_field(obj, "enabled").unwrap_or(true),
                    });
                }
            }
        }
        if analogs.is_empty() {
            analogs = default_analogs();
        }

        Ok(Self {
            baghouse_name,
            // 单路清灰不存在「逐路独立」选择，统一归一为 true
            uniform_mode: if lanes.len() <= 1 { true } else { uniform_mode },
            lanes,
            analogs,
        })
    }
}

fn prefill_pulse(lane: &mut WizardLaneConfig, idx: usize, dict: &BmsPointTable) {
    match lane.pulse_kind {
        PulseSignalKind::IntIndex => {
            let p_idx = if idx == 0 {
                dict.pulse_a_idx.as_ref()
            } else if idx == 1 {
                dict.pulse_b_idx.as_ref()
            } else {
                None
            };
            if let Some(pi) = p_idx {
                lane.pulse_addr = pi.addr.to_string();
                lane.valve_count = pi.max_val.to_string();
            }
        }
        PulseSignalKind::SharedBitmap => {
            if let Some((addr, len)) = bitmap_first_addr_and_len(&dict.pulse_bitmap) {
                lane.pulse_addr = addr;
                lane.valve_count = len.to_string();
            }
        }
        PulseSignalKind::MatrixBitmap => {}
    }
}

fn parse_u16_range(raw: &str, label: &str, min: u16, max: u16) -> Result<u16> {
    let v = raw
        .trim()
        .parse::<u16>()
        .map_err(|_| anyhow::anyhow!("{}无效: {}", label, raw))?;
    if v < min || v > max {
        bail!("{}超出范围 ({}..={}): {}", label, min, max, v);
    }
    Ok(v)
}

fn extract_non_contiguous_overrides(
    start_addr: &str,
    map: &BTreeMap<u16, BitBinding>,
) -> BTreeMap<u16, String> {
    let mut overrides = BTreeMap::new();
    let Some((base, bit)) = parse_address_cell(start_addr.trim()) else {
        return overrides;
    };
    let base_bit = bit.unwrap_or(0);
    for (&idx, b) in map {
        if idx == 0 {
            continue;
        }
        let (exp_addr, exp_bit) = bitmap_at(base, base_bit, idx - 1);
        if b.addr != exp_addr || b.bit != exp_bit {
            overrides.insert(idx, format!("{}:{}", b.addr, b.bit));
        }
    }
    overrides
}

fn encode_overrides(map: &BTreeMap<u16, String>) -> String {
    map.iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| format!("{}={}", k, v.trim()))
        .collect::<Vec<_>>()
        .join(";")
}

fn decode_overrides(raw: &str) -> BTreeMap<u16, String> {
    let mut out = BTreeMap::new();
    for part in raw.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if let Ok(idx) = k.trim().parse::<u16>() {
                let val = v.trim();
                if idx >= 1 && !val.is_empty() {
                    out.insert(idx, val.to_string());
                }
            }
        }
    }
    out
}

fn build_bitmap_from_addr(
    label: &str,
    addr_raw: &str,
    overrides: &BTreeMap<u16, String>,
    count: u16,
    dict_map: Option<&BTreeMap<u16, BitBinding>>,
    table: &mut BmsPointTable,
    tag: &str,
) -> Result<BTreeMap<u16, BitBinding>> {
    let trimmed = addr_raw.trim();
    let has_overrides = overrides.values().any(|v| !v.trim().is_empty());

    // 若无单点手写覆写且与字典首个地址和长度一致，原位继承非连续位图映射
    if !has_overrides && !trimmed.is_empty() {
        if let Some(dm) = dict_map {
            if let Some((d_addr, d_len)) = bitmap_first_addr_and_len(dm) {
                let same_start = parse_address_cell(&d_addr).map(|(a, b)| (a, b.unwrap_or(0)))
                    == parse_address_cell(trimmed).map(|(a, b)| (a, b.unwrap_or(0)));
                if same_start && d_len == count {
                    for b in dm.values() {
                        table.effective_rows.push(ParsedRowInfo {
                            desc: b.desc.clone(),
                            tag: tag.to_string(),
                            addr_str: format!("{}:{}", b.addr, b.bit),
                            is_bitmap: true,
                            note: String::new(),
                        });
                    }
                    return Ok(dm.clone());
                }
            }
        }
    }

    let base_opt = if trimmed.is_empty() {
        None
    } else {
        let (base_addr, base_bit) = parse_hr_address(trimmed, &format!("{}起始", label))?;
        Some((base_addr, base_bit.unwrap_or(0)))
    };

    let mut map = BTreeMap::new();
    for i in 0..count {
        let ch = i + 1;
        let (addr, bit) = if let Some(ov) = overrides.get(&ch).filter(|v| !v.trim().is_empty()) {
            let (a, b) = parse_hr_address(ov.trim(), &format!("{} {}#", label, ch))?;
            let bit_pos = match b {
                Some(explicit_bit) => explicit_bit,
                None => {
                    if let Some((base_addr, base_bit)) = base_opt {
                        let (def_addr, def_bit) = bitmap_at(base_addr, base_bit, i);
                        if a == def_addr { def_bit } else { (i % 16) as u8 }
                    } else {
                        0
                    }
                }
            };
            (a, bit_pos)
        } else if let Some((base_addr, base_bit)) = base_opt {
            bitmap_at(base_addr, base_bit, i)
        } else {
            bail!("{} {}# 寄存器地址不能为空（可填起始地址或逐点填写，示例 40020）", label, ch);
        };
        let desc = format!("{} {}", label, ch);
        table.effective_rows.push(ParsedRowInfo {
            desc: desc.clone(),
            tag: tag.to_string(),
            addr_str: format!("{}:{}", addr, bit),
            is_bitmap: true,
            note: String::new(),
        });
        map.insert(
            ch,
            BitBinding {
                addr,
                bit,
                polarity_high: true,
                desc,
            },
        );
    }
    Ok(map)
}

/// 连续 Bitmap 位映射：支持跨寄存器（如 40032:0 起 24 箱 → 40032:0..15 + 40033:0..7）。
pub fn bitmap_at(base_addr: u16, base_bit: u8, index: u16) -> (u16, u8) {
    let offset = base_bit as u32 + index as u32;
    (
        base_addr.saturating_add((offset / 16) as u16),
        (offset % 16) as u8,
    )
}

fn build_pulse_source(
    lane_name: &str,
    idx: usize,
    lane_total: usize,
    kind: PulseSignalKind,
    addr_raw: &str,
    overrides: &BTreeMap<u16, String>,
    n_ch: u16,
    n_vl: u16,
    dict: Option<&BmsPointTable>,
    table: &mut BmsPointTable,
) -> Result<PulseSource> {
    let trimmed = addr_raw.trim();
    match kind {
        PulseSignalKind::IntIndex => {
            if trimmed.is_empty() {
                bail!(
                    "{} 脉冲阀地址未填写（请点击输入框填写 40001+ 寄存器号）",
                    lane_name
                );
            }
            let (addr, bit) = parse_hr_address(trimmed, &format!("{} 脉冲阀 Int ", lane_name))?;
            if bit.is_some() {
                bail!("{} 脉冲阀为 Int 类型，不应带位号: {}", lane_name, addr_raw);
            }
            let pulse_desc = if lane_total >= 2 && idx == 0 {
                format!("{} 脉冲阀A（1～{}）", lane_name, n_vl)
            } else if idx == 1 {
                format!("{} 脉冲阀B（1～{}）", lane_name, n_vl)
            } else {
                format!("{} 脉冲阀号（1～{}）", lane_name, n_vl)
            };
            table.effective_rows.push(ParsedRowInfo {
                desc: pulse_desc,
                tag: "脉冲阀(Int)".into(),
                addr_str: addr.to_string(),
                is_bitmap: false,
                note: String::new(),
            });
            Ok(PulseSource::SharedIndex(IndexBinding {
                addr,
                max_val: n_vl,
                base: 1,
            }))
        }
        PulseSignalKind::SharedBitmap => {
            let map = build_bitmap_from_addr(
                &format!("{} 脉冲阀", lane_name),
                trimmed,
                overrides,
                n_vl,
                dict.map(|d| &d.pulse_bitmap),
                table,
                "脉冲阀(共用Bool)",
            )?;
            Ok(PulseSource::SharedBitmap(map))
        }
        PulseSignalKind::MatrixBitmap => {
            let (base_addr, base_bit) = parse_hr_address(trimmed, &format!("{} 独立脉冲阀起始", lane_name))?;
            let base_bit = base_bit.unwrap_or(0);
            let mut map = BTreeMap::new();
            let mut idx: u16 = 0;
            for c in 1..=n_ch {
                for v in 1..=n_vl {
                    let (addr, bit) = bitmap_at(base_addr, base_bit, idx);
                    idx = idx.saturating_add(1);
                    let desc = format!("{} {}#箱 脉冲阀{}", lane_name, c, v);
                    table.effective_rows.push(ParsedRowInfo {
                        desc: desc.clone(),
                        tag: "脉冲阀(独立Bool)".into(),
                        addr_str: format!("{}:{}", addr, bit),
                        is_bitmap: true,
                        note: String::new(),
                    });
                    map.insert(
                        (c, v),
                        BitBinding {
                            addr,
                            bit,
                            polarity_high: true,
                            desc,
                        },
                    );
                }
            }
            Ok(PulseSource::MatrixBitmap(map))
        }
    }
}

fn polarity_as_str(p: PoppetPolarity) -> &'static str {
    match p {
        PoppetPolarity::EnergizeToClose => "energize_to_close",
        PoppetPolarity::EnergizeToOpen => "energize_to_open",
    }
}

fn polarity_from_str(s: &str) -> Option<PoppetPolarity> {
    match s {
        "energize_to_close" => Some(PoppetPolarity::EnergizeToClose),
        "energize_to_open" => Some(PoppetPolarity::EnergizeToOpen),
        _ => None,
    }
}

fn esc_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

fn unesc_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 在 JSON 对象顶层查找指定键的值起始位置：跳过字符串字面量与嵌套结构，
/// 避免通道名等字符串值中恰好包含 `"mode":` 时误匹配。
fn find_top_level_value<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let bytes = obj.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut key_start: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
                if depth == 1 {
                    if let Some(ks) = key_start.take() {
                        let raw = &obj[ks..i];
                        if unesc_json(raw) == key {
                            let mut j = i + 1;
                            while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                                j += 1;
                            }
                            if j < bytes.len() && bytes[j] == b':' {
                                j += 1;
                                while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                                    j += 1;
                                }
                                return Some(&obj[j..]);
                            }
                        }
                    }
                }
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                key_start = (depth == 1).then_some(i + 1);
            }
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn extract_str_field(obj: &str, key: &str) -> Option<String> {
    let rest = find_top_level_value(obj, key)?;
    let rest = rest.strip_prefix('"')?;
    let mut escaped = false;
    for (i, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some(unesc_json(&rest[..i]));
        }
    }
    None
}

fn extract_bool_field(obj: &str, key: &str) -> Option<bool> {
    let rest = find_top_level_value(obj, key)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_u64_field(obj: &str, key: &str) -> Option<u64> {
    let rest = find_top_level_value(obj, key)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

fn extract_array_block<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let rest = find_top_level_value(raw, key)?;
    let start = rest.find('[')? + 1;
    let mut depth = 1usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, ch) in rest[start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[start..start + i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_objects(block: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut obj_start = None;
    let mut in_str = false;
    let mut escaped = false;
    for (i, ch) in block.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            '}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(s) = obj_start.take() {
                            out.push(&block[s..=i]);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::decode_frame;
    use crate::excel::parse_bms_matrix;
    use crate::model::{PoppetState, RegisterMap};

    #[test]
    fn test_single_offline_lane_builds_poppet_group_with_polarity() {
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].chamber_count = "2".into();
        prof.lanes[0].valve_count = "3".into();
        prof.lanes[0].poppet_polarity = PoppetPolarity::EnergizeToOpen;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].poppet_off_addr = "40024:0".into();
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();

        let (tbl, timeout_ms) = prof.to_point_table(None).unwrap();
        assert_eq!(timeout_ms, 3000);
        assert_eq!(tbl.views[0].groups.len(), 1);
        assert_eq!(tbl.views[0].groups[0].poppet_polarity, PoppetPolarity::EnergizeToOpen);

        let mut regs = RegisterMap::new();
        regs.insert(40020, 0b00); // 得电=0
        regs.insert(40024, 0b01); // 失电=1 => 反向极性下 1#箱关闭离线
        regs.insert(40028, 0b10); // 2#脉冲阀喷吹
        let frame = decode_frame(&tbl, 0, &regs, &regs, 1);
        assert_eq!(frame.groups[0].chambers[0].coil_state, PoppetState::Closed);
        assert_eq!(frame.groups[0].active_ch_num, 1);
        assert_eq!(frame.groups[0].active_pulse_val, 2);
    }

    #[test]
    fn test_dual_online_lanes_build_two_independent_groups() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.set_all_lanes_mode(CleaningMode::Online);
        prof.lanes[0].chamber_addr = "40009".into();
        prof.lanes[0].pulse_addr = "40015".into();
        prof.lanes[1].chamber_addr = "40011".into();
        prof.lanes[1].pulse_addr = "40017".into();

        let (tbl, _) = prof.to_point_table(None).unwrap();
        assert_eq!(tbl.views[0].groups.len(), 2);

        let mut regs = RegisterMap::new();
        regs.insert(40009, 3);
        regs.insert(40015, 5);
        regs.insert(40011, 7);
        regs.insert(40017, 2);
        let frame = decode_frame(&tbl, 0, &regs, &regs, 1);
        assert!(!frame.groups[0].is_offline);
        assert!(!frame.groups[1].is_offline);
        assert_eq!(frame.groups[0].active_ch_num, 3);
        assert_eq!(frame.groups[0].active_pulse_val, 5);
        assert_eq!(frame.groups[1].active_ch_num, 7);
        assert_eq!(frame.groups[1].active_pulse_val, 2);
    }

    #[test]
    fn test_multi_lane_mixed_offline_and_online() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].chamber_count = "2".into();
        prof.lanes[0].valve_count = "2".into();
        prof.lanes[0].poppet_action_kind = PoppetActionKind::SingleBit;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();

        prof.lanes[1].mode = CleaningMode::Online;
        prof.lanes[1].chamber_count = "4".into();
        prof.lanes[1].valve_count = "4".into();
        prof.lanes[1].chamber_kind = ChamberSignalKind::IntIndex;
        prof.lanes[1].chamber_addr = "40011".into();
        prof.lanes[1].pulse_kind = PulseSignalKind::IntIndex;
        prof.lanes[1].pulse_addr = "40017".into();

        let (tbl, _) = prof.to_point_table(None).unwrap();
        let regs = RegisterMap::new();
        let frame = decode_frame(&tbl, 0, &regs, &regs, 1);
        assert!(frame.groups[0].is_offline);
        assert!(!frame.groups[1].is_offline);
    }

    #[test]
    fn test_prefill_from_dictionary_fills_addresses_without_forcing_mode() {
        let rows = vec![
            vec!["粉尘".into(), "Int".into(), "40001".into(), "".into()],
            vec!["箱体号A（1～24）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀A号（1～13）".into(), "Int".into(), "40015".into(), "".into()],
            vec!["提升阀1得电信号".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀2得电信号".into(), "Bool".into(), "40020:1".into(), "".into()],
        ];
        let dict = parse_bms_matrix(&rows, "common.xlsx".into()).unwrap();

        // 即使字典含提升阀，用户选在线模式时预填绝不篡改模式，只填在线地址
        let mut prof = WizardProfile::default_single();
        prof.set_all_lanes_mode(CleaningMode::Online);
        prof.prefill_from_dictionary(&dict);
        assert_eq!(prof.lanes[0].mode, CleaningMode::Online);
        assert_eq!(prof.lanes[0].chamber_addr, "40009");
        assert_eq!(prof.lanes[0].pulse_addr, "40015");
        assert_eq!(prof.analogs[0].addr, "40001");
    }

    #[test]
    fn test_online_no_chamber_requires_matrix_pulse() {
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].mode = CleaningMode::Online;
        prof.lanes[0].chamber_kind = ChamberSignalKind::None;
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();
        assert!(prof.to_point_table(None).is_err());

        prof.lanes[0].pulse_kind = PulseSignalKind::MatrixBitmap;
        prof.lanes[0].chamber_count = "2".into();
        prof.lanes[0].valve_count = "2".into();
        let (tbl, _) = prof.to_point_table(None).unwrap();
        assert_eq!(tbl.views[0].groups.len(), 1);
    }

    #[test]
    fn test_wizard_profile_json_roundtrip() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        prof.lanes[0].poppet_polarity = PoppetPolarity::EnergizeToOpen;
        prof.lanes[0].poppet_on_addr = "40020".into();
        prof.lanes[0].pulse_addr = "40028".into();
        prof.lanes[1].mode = CleaningMode::Online;
        prof.lanes[1].chamber_addr = "40011".into();
        prof.lanes[1].pulse_addr = "40017".into();
        prof.analogs[0].addr = "40001".into();

        let json = prof.to_json();
        let parsed = WizardProfile::from_json(&json).unwrap();
        assert_eq!(prof, parsed);
    }

    #[test]
    fn test_wizard_rejects_zero_based_addresses() {
        // 占位符/输入若按 0-based 填写（20:0 / 13 / 0），必须明确报错而不是静默错读 40001
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].chamber_count = "2".into();
        prof.lanes[0].valve_count = "2".into();
        prof.lanes[0].poppet_on_addr = "20:0".into();
        prof.lanes[0].pulse_addr = "40028:0".into();
        let err = prof.to_point_table(None).unwrap_err().to_string();
        assert!(err.contains("40001"), "应提示 40001-based: {}", err);

        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_addr = "13".into();
        let err = prof.to_point_table(None).unwrap_err().to_string();
        assert!(err.contains("40001"), "脉冲阀 Int 地址 < 40001 也应报错: {}", err);

        prof.lanes[0].pulse_addr = "40028:0".into();
        prof.analogs[0].addr = "0".into();
        let err = prof.to_point_table(None).unwrap_err().to_string();
        assert!(err.contains("40001"), "模拟量地址 < 40001 也应报错: {}", err);
    }

    #[test]
    fn test_multi_lane_offline_mixed_polarity_does_not_override() {
        // A 路反向极性、B 路默认极性：B 路不得被 A 路静默覆盖
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        for (i, lane) in prof.lanes.iter_mut().enumerate() {
            lane.mode = CleaningMode::Offline;
            lane.chamber_count = "2".into();
            lane.valve_count = "2".into();
            lane.poppet_action_kind = PoppetActionKind::DualBit;
            lane.poppet_on_addr = format!("{}:0", 40020 + i * 4);
            lane.poppet_off_addr = format!("{}:0", 40024 + i * 4);
            lane.pulse_kind = PulseSignalKind::SharedBitmap;
            lane.pulse_addr = format!("{}:0", 40028 + i * 2);
        }
        prof.lanes[0].poppet_polarity = PoppetPolarity::EnergizeToOpen;
        prof.lanes[1].poppet_polarity = PoppetPolarity::EnergizeToClose;

        let (tbl, _) = prof.to_point_table(None).unwrap();
        assert_eq!(tbl.views[0].groups.len(), 2);
        assert_eq!(tbl.views[0].groups[0].poppet_polarity, PoppetPolarity::EnergizeToOpen);
        assert_eq!(tbl.views[0].groups[1].poppet_polarity, PoppetPolarity::EnergizeToClose);

        // A 路：得电=0、失电=1 => 反向极性下关闭；B 路：得电=1、失电=0 => 默认极性下关闭
        let mut regs = RegisterMap::new();
        regs.insert(40020, 0b00);
        regs.insert(40024, 0b01);
        regs.insert(40024 + 4, 0b00);
        regs.insert(40020 + 4, 0b01);
        let frame = decode_frame(&tbl, 0, &regs, &regs, 1);
        assert_eq!(frame.groups[0].chambers[0].coil_state, PoppetState::Closed);
        assert_eq!(frame.groups[1].chambers[0].coil_state, PoppetState::Closed);
    }

    #[test]
    fn test_wizard_lane_signal_keys_are_isolated_per_lane() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        for (i, lane) in prof.lanes.iter_mut().enumerate() {
            lane.mode = CleaningMode::Offline;
            lane.chamber_count = "2".into();
            lane.valve_count = "2".into();
            lane.poppet_action_kind = PoppetActionKind::DualBit;
            lane.poppet_on_addr = format!("{}:0", 40020 + i * 4);
            lane.poppet_off_addr = format!("{}:0", 40024 + i * 4);
            lane.pulse_kind = PulseSignalKind::SharedBitmap;
            lane.pulse_addr = format!("{}:0", 40028 + i * 2);
        }
        let (mut tbl, _) = prof.to_point_table(None).unwrap();
        assert!(tbl.enabled_signals.contains("lane-1:poppet_on"));
        assert!(tbl.enabled_signals.contains("lane-2:poppet_on"));

        // 取消第 1 路得电信号：只影响 lane-1，lane-2 仍保留线圈
        tbl.set_signal_enabled("lane-1:poppet_on", false);
        assert_eq!(tbl.views[0].groups.len(), 2);
        match &tbl.views[0].groups[0].chamber_source {
            ChamberSource::PoppetBitmap { coil_on, coil_off, .. } => {
                assert!(coil_on.is_empty(), "lane-1 得电信号应被取消");
                assert!(!coil_off.is_empty(), "lane-1 失电信号应保留");
            }
            _ => panic!("应为提升阀分组"),
        }
        match &tbl.views[0].groups[1].chamber_source {
            ChamberSource::PoppetBitmap { coil_on, .. } => {
                assert!(!coil_on.is_empty(), "lane-2 不得被 lane-1 的取消操作影响");
            }
            _ => panic!("应为提升阀分组"),
        }
    }

    #[test]
    fn test_per_lane_mismatch_timeout_is_preserved() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        for (i, lane) in prof.lanes.iter_mut().enumerate() {
            lane.mode = CleaningMode::Offline;
            lane.chamber_count = "2".into();
            lane.valve_count = "2".into();
            lane.poppet_action_kind = PoppetActionKind::SingleBit;
            lane.poppet_on_addr = format!("{}:0", 40020 + i * 4);
            lane.poppet_status_kind = PoppetStatusKind::SingleCloseLimit;
            lane.poppet_close_addr = format!("{}:0", 40023 + i * 4);
            lane.pulse_kind = PulseSignalKind::SharedBitmap;
            lane.pulse_addr = format!("{}:0", 40028 + i * 2);
        }
        prof.lanes[0].mismatch_timeout_ms = "1500".into();
        prof.lanes[1].mismatch_timeout_ms = "4500".into();
        let (tbl, global_ms) = prof.to_point_table(None).unwrap();
        assert_eq!(global_ms, 1500);
        assert_eq!(tbl.views[0].groups[0].mismatch_timeout_ms, 1500);
        assert_eq!(tbl.views[0].groups[1].mismatch_timeout_ms, 4500);
        let frame = decode_frame(&tbl, 0, &RegisterMap::new(), &RegisterMap::new(), 1);
        assert_eq!(frame.groups[0].mismatch_timeout_ms, 1500);
        assert_eq!(frame.groups[1].mismatch_timeout_ms, 4500);
    }

    #[test]
    fn test_from_point_table_roundtrip_and_lane_mode_default_pulse() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].chamber_count = "4".into();
        prof.lanes[0].valve_count = "3".into();
        prof.lanes[0].poppet_action_kind = PoppetActionKind::DualBit;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].poppet_off_addr = "40024:0".into();
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();
        prof.lanes[1].mode = CleaningMode::Online;
        prof.lanes[1].chamber_count = "6".into();
        prof.lanes[1].valve_count = "5".into();
        prof.lanes[1].chamber_kind = ChamberSignalKind::IntIndex;
        prof.lanes[1].chamber_addr = "40011".into();
        prof.lanes[1].pulse_kind = PulseSignalKind::IntIndex;
        prof.lanes[1].pulse_addr = "40017".into();

        let (tbl, _) = prof.to_point_table(None).unwrap();
        let back = WizardProfile::from_point_table(&tbl).expect("应能从生效点表回填");
        assert_eq!(back.lanes.len(), 2);
        assert_eq!(back.lanes[0].mode, CleaningMode::Offline);
        assert_eq!(back.lanes[0].poppet_on_addr, "40020");
        assert_eq!(back.lanes[0].pulse_addr, "40028");
        assert_eq!(back.lanes[1].mode, CleaningMode::Online);
        assert_eq!(back.lanes[1].chamber_addr, "40011");
        assert_eq!(back.lanes[1].pulse_addr, "40017");
        assert!(!back.uniform_mode);

        // 逐路切换模式时，地址为空则联动默认脉冲类型
        let mut p = WizardProfile::default_single();
        p.set_lane_count(2);
        p.set_lane_mode(1, CleaningMode::Online);
        assert_eq!(p.lanes[1].pulse_kind, PulseSignalKind::IntIndex);
        p.set_lane_mode(1, CleaningMode::Offline);
        assert_eq!(p.lanes[1].pulse_kind, PulseSignalKind::SharedBitmap);
    }

    #[test]
    fn test_from_point_table_does_not_stack_mode_suffix_into_lane_name() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].name = "A 路".into();
        prof.lanes[0].poppet_action_kind = PoppetActionKind::SingleBit;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_addr = "40028:0".into();
        prof.lanes[1].mode = CleaningMode::Online;
        prof.lanes[1].name = "B 路".into();
        prof.lanes[1].chamber_addr = "40011".into();
        prof.lanes[1].pulse_addr = "40017".into();

        let (tbl, _) = prof.to_point_table(None).unwrap();
        let back = WizardProfile::from_point_table(&tbl).unwrap();
        assert_eq!(back.lanes[0].name, "A 路");
        assert_eq!(back.lanes[1].name, "B 路");

        // 反复打开向导再应用，后缀不应叠加
        let (tbl2, _) = back.to_point_table(None).unwrap();
        let back2 = WizardProfile::from_point_table(&tbl2).unwrap();
        assert_eq!(back2.lanes[0].name, "A 路");
        assert_eq!(back2.lanes[1].name, "B 路");
        let (tbl3, _) = back2.to_point_table(None).unwrap();
        assert_eq!(tbl3.views[0].groups[0].name, "A 路 (离线) · 12箱×13阀");
        assert_eq!(tbl3.views[0].groups[1].name, "B 路 (在线) · 12箱×13阀");
    }

    #[test]
    fn test_json_parser_ignores_key_like_text_in_string_values_and_checks_version() {
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].name = "A \"mode\": \"online\" 路".into();
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_addr = "40028:0".into();
        let json = prof.to_json();
        let parsed = WizardProfile::from_json(&json).unwrap();
        assert_eq!(parsed.lanes[0].name, prof.lanes[0].name);
        assert_eq!(parsed.lanes[0].mode, CleaningMode::Offline);

        let bad_ver = json.replace("\"version\": 1", "\"version\": 2");
        assert!(WizardProfile::from_json(&bad_ver).is_err());
    }

    #[test]
    fn test_draft_addresses_expands_bitmap_and_filters_zero_based() {
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].chamber_count = "20".into();
        prof.lanes[0].valve_count = "2".into();
        prof.lanes[0].poppet_action_kind = PoppetActionKind::SingleBit;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();
        prof.analogs[0].addr = "20".into(); // 0-based 非法地址不应进入探测集
        let addrs = prof.draft_addresses();
        assert!(addrs.contains(&40020));
        assert!(addrs.contains(&40021), "20 箱跨 2 个寄存器");
        assert!(addrs.contains(&40028));
        assert!(!addrs.contains(&20));
    }

    #[test]
    fn test_wizard_save_as_xlsx_roundtrip_offline_and_custom_analog() {
        let mut profile = WizardProfile::default_single();
        let lane = &mut profile.lanes[0];
        lane.chamber_count = "4".into();
        lane.valve_count = "3".into();
        lane.poppet_action_kind = PoppetActionKind::DualBit;
        lane.poppet_on_addr = "40020:0".into();
        lane.poppet_off_addr = "40024:0".into();
        lane.poppet_status_kind = PoppetStatusKind::SingleCloseLimit;
        lane.poppet_close_addr = "40026:0".into();
        lane.pulse_addr = "40028:0".into();
        profile.analogs.push(WizardAnalogItem {
            name: "风机频率".into(),
            addr: "40010".into(),
            enabled: true,
        });

        let (table, _) = profile.to_point_table(None).unwrap();
        let out_path = std::env::temp_dir().join("pulsescope_test_roundtrip_offline.xlsx");
        crate::excel::export_bms_template_xlsx(&table, &out_path).unwrap();
        let reloaded = crate::excel::load_bms_excel(&out_path).unwrap();
        let _ = std::fs::remove_file(&out_path);

        assert_eq!(reloaded.poppet_coil_on.len(), 4);
        assert_eq!(reloaded.poppet_coil_off.len(), 4);
        assert_eq!(reloaded.poppet_limit_close.len(), 4);
        assert_eq!(reloaded.pulse_bitmap.len(), 3);
        assert!(
            reloaded
                .analogs
                .iter()
                .any(|a| a.name == "风机频率" && a.addr == 40010),
            "自定义模拟量另存为 .xlsx 后应能被重新导入识别"
        );
    }

    #[test]
    fn test_wizard_save_as_xlsx_roundtrip_dual_online_int() {
        let mut profile = WizardProfile::default_single();
        profile.set_lane_count(2);
        profile.set_all_lanes_mode(CleaningMode::Online);
        profile.lanes[0].chamber_kind = ChamberSignalKind::IntIndex;
        profile.lanes[0].chamber_addr = "40009".into();
        profile.lanes[0].chamber_count = "12".into();
        profile.lanes[0].pulse_kind = PulseSignalKind::IntIndex;
        profile.lanes[0].pulse_addr = "40015".into();
        profile.lanes[0].valve_count = "13".into();

        profile.lanes[1].chamber_kind = ChamberSignalKind::IntIndex;
        profile.lanes[1].chamber_addr = "40010".into();
        profile.lanes[1].chamber_count = "10".into();
        profile.lanes[1].pulse_kind = PulseSignalKind::IntIndex;
        profile.lanes[1].pulse_addr = "40016".into();
        profile.lanes[1].valve_count = "11".into();

        let (table, _) = profile.to_point_table(None).unwrap();
        let out_path = std::env::temp_dir().join("pulsescope_test_roundtrip_dual_online.xlsx");
        crate::excel::export_bms_template_xlsx(&table, &out_path).unwrap();
        let reloaded = crate::excel::load_bms_excel(&out_path).unwrap();
        let _ = std::fs::remove_file(&out_path);

        assert_eq!(reloaded.chamber_a_idx.as_ref().map(|b| (b.addr, b.max_val)), Some((40009, 12)));
        assert_eq!(reloaded.chamber_b_idx.as_ref().map(|b| (b.addr, b.max_val)), Some((40010, 10)));
        assert_eq!(reloaded.pulse_a_idx.as_ref().map(|b| (b.addr, b.max_val)), Some((40015, 13)));
        assert_eq!(reloaded.pulse_b_idx.as_ref().map(|b| (b.addr, b.max_val)), Some((40016, 11)));
    }

    #[test]
    fn test_validate_structure_allows_blank_addresses_for_manual_entry() {
        let profile = WizardProfile::default_single();
        assert!(profile.lanes[0].poppet_on_addr.is_empty());
        assert!(profile.lanes[0].pulse_addr.is_empty());
        assert!(
            profile.validate_structure().is_ok(),
            "引导定型阶段不应要求预先填写寄存器地址"
        );
    }

    #[test]
    fn test_manual_non_contiguous_overrides_and_json_roundtrip() {
        let mut profile = WizardProfile::default_single();
        let lane = &mut profile.lanes[0];
        lane.chamber_count = "3".into();
        lane.valve_count = "2".into();
        lane.poppet_action_kind = PoppetActionKind::SingleBit;
        // 不填起始地址，纯逐点手写非连续提升阀寄存器号
        lane.poppet_on_overrides.insert(1, "40020:0".into());
        lane.poppet_on_overrides.insert(2, "40020:5".into());
        lane.poppet_on_overrides.insert(3, "40025:2".into());
        // 脉冲阀填起址 + 覆写第 2# 阀
        lane.pulse_addr = "40028:0".into();
        lane.pulse_overrides.insert(2, "40030:4".into());

        let json = profile.to_json();
        let restored = WizardProfile::from_json(&json).unwrap();
        assert_eq!(restored.lanes[0].poppet_on_overrides, profile.lanes[0].poppet_on_overrides);
        assert_eq!(restored.lanes[0].pulse_overrides, profile.lanes[0].pulse_overrides);

        let draft = restored.draft_addresses();
        assert!(draft.contains(&40020) && draft.contains(&40025) && draft.contains(&40028) && draft.contains(&40030));

        let (table, _) = restored.to_point_table(None).unwrap();
        assert_eq!(table.poppet_coil_on.get(&1).map(|b| (b.addr, b.bit)), Some((40020, 0)));
        assert_eq!(table.poppet_coil_on.get(&2).map(|b| (b.addr, b.bit)), Some((40020, 5)));
        assert_eq!(table.poppet_coil_on.get(&3).map(|b| (b.addr, b.bit)), Some((40025, 2)));
        match &table.views[0].groups[0].pulse_source {
            PulseSource::SharedBitmap(m) => {
                assert_eq!(m.get(&1).map(|b| (b.addr, b.bit)), Some((40028, 0)));
                assert_eq!(m.get(&2).map(|b| (b.addr, b.bit)), Some((40030, 4)));
            }
            other => panic!("expected SharedBitmap, got {:?}", other),
        }
    }

    #[test]
    fn test_online_mode_strips_poppet_name_and_bit_suffixes() {
        let mut prof = WizardProfile::default_single();
        prof.lanes[0].name = "提升阀".into();
        prof.lanes[0].mode = CleaningMode::Offline;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_kind = PulseSignalKind::SharedBitmap;
        prof.lanes[0].pulse_addr = "40028:0".into();

        // 切到在线模式并切脉冲为 Int 后，不应残留「提升阀」名称或 `:0` 位后标
        prof.set_all_lanes_mode(CleaningMode::Online);
        prof.lanes[0].pulse_kind = PulseSignalKind::IntIndex;
        prof.lanes[0].sanitize_for_locked_structure(0);

        assert_eq!(prof.lanes[0].name, "A 路");
        assert!(!prof.lanes[0].name.contains("提升阀"));
        assert_eq!(prof.lanes[0].pulse_addr, "40028");
        assert_eq!(prof.lanes[0].poppet_on_addr, "40020");
        assert!(!prof.lanes[0].pulse_addr.contains(':'));

        // Bool 位图有效点位也不应带 `:0` 后标
        assert_eq!(
            prof.lanes[0].effective_point_addr(PointSlotKind::PoppetOn, 1),
            "40020"
        );
        assert_eq!(
            prof.lanes[0].effective_point_addr(PointSlotKind::PoppetOn, 17),
            "40021"
        );
    }

    #[test]
    fn test_online_preview_table_has_zero_poppet_groups_and_single_lane_sets_uniform() {
        let mut prof = WizardProfile::default_single();
        prof.set_lane_count(3);
        prof.uniform_mode = false;
        prof.lanes[0].name = "提升阀".into();
        prof.set_lane_count(1);
        assert!(prof.uniform_mode, "切回单路清灰时应自动恢复 uniform_mode");

        prof.set_all_lanes_mode(CleaningMode::Online);
        prof.lanes[0].chamber_kind = ChamberSignalKind::IntIndex;
        prof.lanes[0].pulse_kind = PulseSignalKind::IntIndex;
        let preview = prof.to_preview_point_table();
        assert_eq!(preview.views[0].groups.len(), 1);
        let g = &preview.views[0].groups[0];
        assert!(!g.name.contains("提升阀"));
        assert!(g.name.contains("在线"));
        assert!(matches!(g.chamber_source, ChamberSource::OnlineIndex(_)));

        // 未填写箱体号时应明确提示「地址未填写」，而不是「地址无效: 」
        let err = prof.to_point_table(None).unwrap_err().to_string();
        assert!(
            err.contains("未填写"),
            "空地址应明确提示未填写而非地址无效: {}",
            err
        );
    }

    #[test]
    fn test_single_lane_always_uniform_no_mixed_choice() {
        // 单路清灰不存在「逐路独立选择离线/在线」的逻辑
        let mut prof = WizardProfile::default_single();
        prof.uniform_mode = false;
        assert_eq!(prof.lanes.len(), 1);

        // JSON 反序列化后单路统一归一为 uniform_mode = true
        let restored = WizardProfile::from_json(&prof.to_json()).unwrap();
        assert_eq!(restored.lanes.len(), 1);
        assert!(restored.uniform_mode, "单路配置不应保存逐路独立模式");

        // 2 路及以上保留逐路独立能力
        let mut two = WizardProfile::default_single();
        two.set_lane_count(2);
        two.uniform_mode = false;
        let restored_two = WizardProfile::from_json(&two.to_json()).unwrap();
        assert!(!restored_two.uniform_mode, "双路应保留逐路独立模式");
    }

    #[test]
    fn test_baghouse_name_validation_and_json_roundtrip() {
        let mut p = WizardProfile::default_single();
        assert!(p.validate_baghouse_name().is_err());
        p.baghouse_name = "3号高炉出铁场1#布袋除尘器".into();
        assert_eq!(p.validate_baghouse_name().unwrap(), "3号高炉出铁场1#布袋除尘器");
        let j = p.to_json();
        let parsed = WizardProfile::from_json(&j).unwrap();
        assert_eq!(parsed.baghouse_name, "3号高炉出铁场1#布袋除尘器");
        let prev = parsed.to_preview_point_table();
        assert_eq!(prev.source_name, "3号高炉出铁场1#布袋除尘器");
    }
}
