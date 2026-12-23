use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use crate::excel::{build_dynamic_views, parse_address_cell};
use crate::model::{
    AnalogChannel, BitBinding, BmsPointTable, IndexBinding, ParsedRowInfo, PoppetPolarity,
};

/// 公共配置项目类型。
///
/// Excel 导入解析与界面手动配置都落到同一组语义配置项上，最终生成同一个
/// [`BmsPointTable`]，因此解码、波形、寄存器视图完全共用，不存在两套配置逻辑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommonItemKind {
    /// 工艺模拟量 (Int 寄存器)
    Analog,
    /// 提升阀得电 (线圈)
    PoppetCoilOn,
    /// 提升阀失电 (线圈)
    PoppetCoilOff,
    /// 提升阀开到位 (限位)
    PoppetLimitOpen,
    /// 提升阀关到位 (限位)
    PoppetLimitClose,
    /// 提升阀下压 (命令)
    PoppetCmdDown,
    /// 提升阀上拉 (命令)
    PoppetCmdUp,
    /// 共用脉冲阀 (Bitmap)
    PulseBitmap,
    /// 箱体号 A 列 (序号寄存器)
    ChamberIndexA,
    /// 箱体号 B 列 (序号寄存器)
    ChamberIndexB,
    /// 脉冲阀号 A 列 (序号寄存器)
    PulseIndexA,
    /// 脉冲阀号 B 列 (序号寄存器)
    PulseIndexB,
    /// 左岸箱体 (Bitmap)
    ChamberBitmapLeft,
    /// 右岸箱体 (Bitmap)
    ChamberBitmapRight,
}

impl CommonItemKind {
    pub fn is_bitmap_signal(self) -> bool {
        matches!(
            self,
            Self::PoppetCoilOn
                | Self::PoppetCoilOff
                | Self::PoppetLimitOpen
                | Self::PoppetLimitClose
                | Self::PoppetCmdDown
                | Self::PoppetCmdUp
                | Self::PulseBitmap
                | Self::ChamberBitmapLeft
                | Self::ChamberBitmapRight
        )
    }
}

/// 一条公共配置项：导入时由点表抽取，手动时直接编辑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonConfigEntry {
    pub id: String,
    pub category: &'static str,
    pub label: String,
    pub kind: CommonItemKind,
    /// 地址文本：Bitmap 信号为起始 `地址:位`（如 `40020:0`），模拟量/序号为寄存器地址（如 `40001`）。
    pub addr: String,
    /// 数量/范围文本：Bitmap 信号为箱/阀数量，序号类为最大序号；模拟量不使用。
    pub span: String,
    pub span_hint: &'static str,
}

impl CommonConfigEntry {
    pub fn has_span(&self) -> bool {
        !matches!(self.kind, CommonItemKind::Analog)
    }
}

/// 从点表抽取时保留的非连续 Bitmap 原始映射（若用户未修改对应地址/数量，应用时原样还原，避免跳位错位）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreservedBitmap {
    pub orig_addr: String,
    pub orig_span: String,
    pub map: BTreeMap<u16, BitBinding>,
}

/// 导入配置与手动配置共用的公共配置项集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonConfig {
    pub entries: Vec<CommonConfigEntry>,
    pub poppet_polarity: PoppetPolarity,
    pub preserved_bitmaps: BTreeMap<String, PreservedBitmap>,
    pub preserved_status_bits: Vec<BitBinding>,
}

impl Default for CommonConfig {
    fn default() -> Self {
        Self::defaults()
    }
}

fn analog_entry(id: &str, label: &str, addr: String) -> CommonConfigEntry {
    CommonConfigEntry {
        id: id.to_string(),
        category: "模拟量",
        label: label.to_string(),
        kind: CommonItemKind::Analog,
        addr,
        span: String::new(),
        span_hint: "",
    }
}

fn signal_entry(
    id: &str,
    category: &'static str,
    label: &str,
    kind: CommonItemKind,
    addr: String,
    span: String,
    span_hint: &'static str,
) -> CommonConfigEntry {
    CommonConfigEntry {
        id: id.to_string(),
        category,
        label: label.to_string(),
        kind,
        addr,
        span,
        span_hint,
    }
}

fn index_entry(
    id: &str,
    category: &'static str,
    label: &str,
    kind: CommonItemKind,
    addr: String,
    span: String,
    span_hint: &'static str,
) -> CommonConfigEntry {
    CommonConfigEntry {
        id: id.to_string(),
        category,
        label: label.to_string(),
        kind,
        addr,
        span,
        span_hint,
    }
}

fn bitmap_base_and_span(map: &BTreeMap<u16, BitBinding>) -> (String, String) {
    if map.is_empty() {
        return (String::new(), String::new());
    }
    let min_k = *map.keys().min().unwrap();
    let max_k = *map.keys().max().unwrap();
    let Some(b) = map.get(&min_k) else {
        return (String::new(), String::new());
    };
    let span = max_k.saturating_sub(min_k) + 1;
    (format!("{}:{}", b.addr, b.bit), span.to_string())
}

fn index_addr_and_span(idx: &Option<IndexBinding>) -> (String, String) {
    match idx {
        Some(i) => (i.addr.to_string(), i.max_val.to_string()),
        None => (String::new(), String::new()),
    }
}

/// 从已解析的 [`BmsPointTable`] 抽取公共配置项（Excel 导入后的统一视图）。
pub fn common_config_from_table(table: &BmsPointTable) -> CommonConfig {
    const STD_ANALOGS: [(&str, &str); 6] = [
        ("粉尘", "analog:dust"),
        ("静电", "analog:static"),
        ("压力 1", "analog:p1"),
        ("压力 2", "analog:p2"),
        ("压力 3", "analog:p3"),
        ("压力 4", "analog:p4"),
    ];

    let norm = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let mut matched = BTreeSet::new();
    let mut entries = Vec::new();

    for (name, id) in STD_ANALOGS {
        let key = norm(name);
        let found = table
            .analogs
            .iter()
            .enumerate()
            .find(|(i, a)| !matched.contains(i) && norm(&a.name).contains(&key));
        let addr = match found {
            Some((i, a)) => {
                matched.insert(i);
                a.addr.to_string()
            }
            None => String::new(),
        };
        entries.push(analog_entry(id, name, addr));
    }
    for (i, a) in table.analogs.iter().enumerate() {
        if matched.contains(&i) {
            continue;
        }
        entries.push(analog_entry(
            &format!("analog:extra:{i}"),
            &a.name,
            a.addr.to_string(),
        ));
    }

    let (on_addr, on_span) = bitmap_base_and_span(&table.poppet_coil_on);
    entries.push(signal_entry(
        "poppet:coil_on",
        "提升阀线圈",
        "提升阀得电",
        CommonItemKind::PoppetCoilOn,
        on_addr,
        on_span,
        "箱数",
    ));
    let (off_addr, off_span) = bitmap_base_and_span(&table.poppet_coil_off);
    entries.push(signal_entry(
        "poppet:coil_off",
        "提升阀线圈",
        "提升阀失电",
        CommonItemKind::PoppetCoilOff,
        off_addr,
        off_span,
        "箱数",
    ));

    let (open_addr, open_span) = bitmap_base_and_span(&table.poppet_limit_open);
    entries.push(signal_entry(
        "poppet:limit_open",
        "提升阀限位",
        "开到位",
        CommonItemKind::PoppetLimitOpen,
        open_addr,
        open_span,
        "箱数",
    ));
    let (close_addr, close_span) = bitmap_base_and_span(&table.poppet_limit_close);
    entries.push(signal_entry(
        "poppet:limit_close",
        "提升阀限位",
        "关到位",
        CommonItemKind::PoppetLimitClose,
        close_addr,
        close_span,
        "箱数",
    ));

    let (down_addr, down_span) = bitmap_base_and_span(&table.poppet_cmd_down);
    entries.push(signal_entry(
        "poppet:cmd_down",
        "提升阀命令",
        "下压",
        CommonItemKind::PoppetCmdDown,
        down_addr,
        down_span,
        "箱数",
    ));
    let (up_addr, up_span) = bitmap_base_and_span(&table.poppet_cmd_up);
    entries.push(signal_entry(
        "poppet:cmd_up",
        "提升阀命令",
        "上拉",
        CommonItemKind::PoppetCmdUp,
        up_addr,
        up_span,
        "箱数",
    ));

    let (pulse_addr, pulse_span) = bitmap_base_and_span(&table.pulse_bitmap);
    entries.push(signal_entry(
        "pulse:bitmap",
        "脉冲阀",
        "共用脉冲阀 Bitmap",
        CommonItemKind::PulseBitmap,
        pulse_addr,
        pulse_span,
        "阀数",
    ));

    let (ca_addr, ca_span) = index_addr_and_span(&table.chamber_a_idx);
    entries.push(index_entry(
        "index:chamber_a",
        "箱体号 / 脉冲阀号",
        "箱体号 A 列",
        CommonItemKind::ChamberIndexA,
        ca_addr,
        ca_span,
        "最大箱号",
    ));
    let (cb_addr, cb_span) = index_addr_and_span(&table.chamber_b_idx);
    entries.push(index_entry(
        "index:chamber_b",
        "箱体号 / 脉冲阀号",
        "箱体号 B 列",
        CommonItemKind::ChamberIndexB,
        cb_addr,
        cb_span,
        "最大箱号",
    ));
    let (pa_addr, pa_span) = index_addr_and_span(&table.pulse_a_idx);
    entries.push(index_entry(
        "index:pulse_a",
        "箱体号 / 脉冲阀号",
        "脉冲阀号 A 列",
        CommonItemKind::PulseIndexA,
        pa_addr,
        pa_span,
        "最大阀号",
    ));
    let (pb_addr, pb_span) = index_addr_and_span(&table.pulse_b_idx);
    entries.push(index_entry(
        "index:pulse_b",
        "箱体号 / 脉冲阀号",
        "脉冲阀号 B 列",
        CommonItemKind::PulseIndexB,
        pb_addr,
        pb_span,
        "最大阀号",
    ));

    let (left_addr, left_span) = bitmap_base_and_span(&table.left_ch_bitmap);
    entries.push(signal_entry(
        "chamber:left",
        "箱体 Bitmap",
        "左岸箱体号 Bitmap",
        CommonItemKind::ChamberBitmapLeft,
        left_addr,
        left_span,
        "箱数",
    ));
    let (right_addr, right_span) = bitmap_base_and_span(&table.right_ch_bitmap);
    entries.push(signal_entry(
        "chamber:right",
        "箱体 Bitmap",
        "右岸箱体号 Bitmap",
        CommonItemKind::ChamberBitmapRight,
        right_addr,
        right_span,
        "箱数",
    ));

    let mut preserved_bitmaps = BTreeMap::new();
    let mut keep_bitmap = |id: &str, map: &BTreeMap<u16, BitBinding>| {
        if !map.is_empty() {
            if let Some(e) = entries.iter().find(|e| e.id == id) {
                preserved_bitmaps.insert(
                    id.to_string(),
                    PreservedBitmap {
                        orig_addr: e.addr.clone(),
                        orig_span: e.span.clone(),
                        map: map.clone(),
                    },
                );
            }
        }
    };
    keep_bitmap("poppet:coil_on", &table.poppet_coil_on);
    keep_bitmap("poppet:coil_off", &table.poppet_coil_off);
    keep_bitmap("poppet:limit_open", &table.poppet_limit_open);
    keep_bitmap("poppet:limit_close", &table.poppet_limit_close);
    keep_bitmap("poppet:cmd_down", &table.poppet_cmd_down);
    keep_bitmap("poppet:cmd_up", &table.poppet_cmd_up);
    keep_bitmap("pulse:bitmap", &table.pulse_bitmap);
    keep_bitmap("chamber:left", &table.left_ch_bitmap);
    keep_bitmap("chamber:right", &table.right_ch_bitmap);

    CommonConfig {
        entries,
        poppet_polarity: table.poppet_polarity,
        preserved_bitmaps,
        preserved_status_bits: table.status_bits.clone(),
    }
}

impl CommonConfig {
    /// 手动配置的公共配置项骨架：只列出项目分类与字段提示，地址/数量全部留空，
    /// 由用户填写实际使用的项目（不预置、不假设任何模板地址）。
    pub fn defaults() -> Self {
        let mut entries = Vec::new();
        for (id, label) in [
            ("analog:dust", "粉尘"),
            ("analog:static", "静电"),
            ("analog:p1", "压力 1"),
            ("analog:p2", "压力 2"),
            ("analog:p3", "压力 3"),
            ("analog:p4", "压力 4"),
        ] {
            entries.push(analog_entry(id, label, String::new()));
        }

        for (id, label, kind, hint) in [
            ("poppet:coil_on", "提升阀得电", CommonItemKind::PoppetCoilOn, "箱数"),
            ("poppet:coil_off", "提升阀失电", CommonItemKind::PoppetCoilOff, "箱数"),
        ] {
            entries.push(signal_entry(id, "提升阀线圈", label, kind, String::new(), String::new(), hint));
        }

        for (id, label, kind) in [
            ("poppet:limit_open", "开到位", CommonItemKind::PoppetLimitOpen),
            ("poppet:limit_close", "关到位", CommonItemKind::PoppetLimitClose),
        ] {
            entries.push(signal_entry(id, "提升阀限位", label, kind, String::new(), String::new(), "箱数"));
        }

        for (id, label, kind) in [
            ("poppet:cmd_down", "下压", CommonItemKind::PoppetCmdDown),
            ("poppet:cmd_up", "上拉", CommonItemKind::PoppetCmdUp),
        ] {
            entries.push(signal_entry(id, "提升阀命令", label, kind, String::new(), String::new(), "箱数"));
        }

        entries.push(signal_entry(
            "pulse:bitmap",
            "脉冲阀",
            "共用脉冲阀 Bitmap",
            CommonItemKind::PulseBitmap,
            String::new(),
            String::new(),
            "阀数",
        ));

        for (id, label, kind, hint) in [
            ("index:chamber_a", "箱体号 A 列", CommonItemKind::ChamberIndexA, "最大箱号"),
            ("index:chamber_b", "箱体号 B 列", CommonItemKind::ChamberIndexB, "最大箱号"),
            ("index:pulse_a", "脉冲阀号 A 列", CommonItemKind::PulseIndexA, "最大阀号"),
            ("index:pulse_b", "脉冲阀号 B 列", CommonItemKind::PulseIndexB, "最大阀号"),
        ] {
            entries.push(index_entry(id, "箱体号 / 脉冲阀号", label, kind, String::new(), String::new(), hint));
        }

        for (id, label, kind) in [
            ("chamber:left", "左岸箱体号 Bitmap", CommonItemKind::ChamberBitmapLeft),
            ("chamber:right", "右岸箱体号 Bitmap", CommonItemKind::ChamberBitmapRight),
        ] {
            entries.push(signal_entry(id, "箱体 Bitmap", label, kind, String::new(), String::new(), "箱数"));
        }

        Self {
            entries,
            poppet_polarity: PoppetPolarity::default(),
            preserved_bitmaps: BTreeMap::new(),
            preserved_status_bits: Vec::new(),
        }
    }

    pub fn from_table(table: &BmsPointTable) -> Self {
        common_config_from_table(table)
    }

    /// 生成与 Excel 导入完全相同结构的 [`BmsPointTable`]（共用 `build_dynamic_views`）。
    pub fn to_table(&self) -> Result<BmsPointTable> {
        let mut table = BmsPointTable {
            source_name: "手动配置".into(),
            poppet_polarity: self.poppet_polarity,
            status_bits: self.preserved_status_bits.clone(),
            ..Default::default()
        };
        for sb in &self.preserved_status_bits {
            table.effective_rows.push(ParsedRowInfo {
                desc: sb.desc.clone(),
                tag: "除尘器状态".into(),
                addr_str: format!("{}:{}", sb.addr, sb.bit),
                is_bitmap: true,
                note: String::new(),
            });
        }

        for entry in &self.entries {
            let addr_raw = entry.addr.trim();
            if addr_raw.is_empty() {
                continue;
            }
            match entry.kind {
                CommonItemKind::Analog => {
                    let (addr, bit) = parse_address_cell(addr_raw).ok_or_else(|| {
                        anyhow::anyhow!(
                            "模拟量「{}」地址无效: {}（示例 40001）",
                            entry.label,
                            entry.addr
                        )
                    })?;
                    if bit.is_some() {
                        bail!(
                            "模拟量「{}」应为 Int 寄存器地址（如 40001）: {}",
                            entry.label,
                            entry.addr
                        );
                    }
                    table.analogs.push(AnalogChannel {
                        name: entry.label.clone(),
                        addr,
                        note: String::new(),
                    });
                    table.effective_rows.push(ParsedRowInfo {
                        desc: entry.label.clone(),
                        tag: "工艺模拟量".into(),
                        addr_str: addr.to_string(),
                        is_bitmap: false,
                        note: String::new(),
                    });
                    table.enabled_analogs.insert(addr);
                }
                kind if kind.is_bitmap_signal() => {
                    let preserved = self.preserved_bitmaps.get(&entry.id).filter(|p| {
                        p.orig_addr.trim() == addr_raw && p.orig_span.trim() == entry.span.trim()
                    });
                    if let Some(p) = preserved {
                        let tag = match kind {
                            CommonItemKind::PoppetCoilOn => "提升阀得电(线圈)",
                            CommonItemKind::PoppetCoilOff => "提升阀失电(线圈)",
                            CommonItemKind::PoppetLimitOpen => "提升阀开到位(限位)",
                            CommonItemKind::PoppetLimitClose => "提升阀关到位(限位)",
                            CommonItemKind::PoppetCmdDown => "提升阀下压(命令)",
                            CommonItemKind::PoppetCmdUp => "提升阀上拉(命令)",
                            CommonItemKind::PulseBitmap => "脉冲阀(Bitmap)",
                            CommonItemKind::ChamberBitmapLeft => "左岸箱体(Bitmap)",
                            CommonItemKind::ChamberBitmapRight => "右岸箱体(Bitmap)",
                            _ => unreachable!("is_bitmap_signal 已覆盖全部分支"),
                        };
                        for (&ch, bind) in &p.map {
                            match kind {
                                CommonItemKind::PoppetCoilOn => {
                                    table.poppet_coil_on.insert(ch, bind.clone());
                                }
                                CommonItemKind::PoppetCoilOff => {
                                    table.poppet_coil_off.insert(ch, bind.clone());
                                }
                                CommonItemKind::PoppetLimitOpen => {
                                    table.poppet_limit_open.insert(ch, bind.clone());
                                }
                                CommonItemKind::PoppetLimitClose => {
                                    table.poppet_limit_close.insert(ch, bind.clone());
                                }
                                CommonItemKind::PoppetCmdDown => {
                                    table.poppet_cmd_down.insert(ch, bind.clone());
                                }
                                CommonItemKind::PoppetCmdUp => {
                                    table.poppet_cmd_up.insert(ch, bind.clone());
                                }
                                CommonItemKind::PulseBitmap => {
                                    table.pulse_bitmap.insert(ch, bind.clone());
                                }
                                CommonItemKind::ChamberBitmapLeft => {
                                    table.left_ch_bitmap.insert(ch, bind.clone());
                                }
                                CommonItemKind::ChamberBitmapRight => {
                                    table.right_ch_bitmap.insert(ch, bind.clone());
                                }
                                _ => unreachable!(),
                            }
                            table.effective_rows.push(ParsedRowInfo {
                                desc: bind.desc.clone(),
                                tag: tag.to_string(),
                                addr_str: format!("{}:{}", bind.addr, bind.bit),
                                is_bitmap: true,
                                note: String::new(),
                            });
                        }
                        continue;
                    }
                    let (base_addr, base_bit) = parse_address_cell(addr_raw).ok_or_else(|| {
                        anyhow::anyhow!(
                            "{}「{}」地址无效: {}（示例 40020:0）",
                            entry.category,
                            entry.label,
                            entry.addr
                        )
                    })?;
                    let base_bit = base_bit.unwrap_or(0);
                    let span = parse_span(entry)?;
                    for i in 0..span {
                        let ch = i + 1;
                        let (addr, bit) = bitmap_at(base_addr, base_bit, i);
                        let (desc, tag) = match kind {
                            CommonItemKind::PoppetCoilOn => {
                                (format!("提升阀{}得电信号", ch), "提升阀得电(线圈)")
                            }
                            CommonItemKind::PoppetCoilOff => {
                                (format!("提升阀{}失电信号", ch), "提升阀失电(线圈)")
                            }
                            CommonItemKind::PoppetLimitOpen => {
                                (format!("提升阀{}开到位", ch), "提升阀开到位(限位)")
                            }
                            CommonItemKind::PoppetLimitClose => {
                                (format!("提升阀{}关到位", ch), "提升阀关到位(限位)")
                            }
                            CommonItemKind::PoppetCmdDown => {
                                (format!("提升阀{}下压", ch), "提升阀下压(命令)")
                            }
                            CommonItemKind::PoppetCmdUp => {
                                (format!("提升阀{}上拉", ch), "提升阀上拉(命令)")
                            }
                            CommonItemKind::PulseBitmap => {
                                (format!("脉冲阀 {}", ch), "脉冲阀(Bitmap)")
                            }
                            CommonItemKind::ChamberBitmapLeft => {
                                (format!("左岸箱体号 {}", ch), "左岸箱体(Bitmap)")
                            }
                            CommonItemKind::ChamberBitmapRight => {
                                (format!("右岸箱体号 {}", ch), "右岸箱体(Bitmap)")
                            }
                            _ => unreachable!("is_bitmap_signal 已覆盖全部分支"),
                        };
                        let bind = BitBinding {
                            addr,
                            bit,
                            polarity_high: true,
                            desc: desc.clone(),
                        };
                        match kind {
                            CommonItemKind::PoppetCoilOn => {
                                table.poppet_coil_on.insert(ch, bind);
                            }
                            CommonItemKind::PoppetCoilOff => {
                                table.poppet_coil_off.insert(ch, bind);
                            }
                            CommonItemKind::PoppetLimitOpen => {
                                table.poppet_limit_open.insert(ch, bind);
                            }
                            CommonItemKind::PoppetLimitClose => {
                                table.poppet_limit_close.insert(ch, bind);
                            }
                            CommonItemKind::PoppetCmdDown => {
                                table.poppet_cmd_down.insert(ch, bind);
                            }
                            CommonItemKind::PoppetCmdUp => {
                                table.poppet_cmd_up.insert(ch, bind);
                            }
                            CommonItemKind::PulseBitmap => {
                                table.pulse_bitmap.insert(ch, bind);
                            }
                            CommonItemKind::ChamberBitmapLeft => {
                                table.left_ch_bitmap.insert(ch, bind);
                            }
                            CommonItemKind::ChamberBitmapRight => {
                                table.right_ch_bitmap.insert(ch, bind);
                            }
                            _ => unreachable!(),
                        }
                        table.effective_rows.push(ParsedRowInfo {
                            desc,
                            tag: tag.to_string(),
                            addr_str: format!("{}:{}", addr, bit),
                            is_bitmap: true,
                            note: String::new(),
                        });
                    }
                }
                _ => {
                    let (addr, bit) = parse_address_cell(addr_raw).ok_or_else(|| {
                        anyhow::anyhow!(
                            "{}「{}」地址无效: {}（示例 40009）",
                            entry.category,
                            entry.label,
                            entry.addr
                        )
                    })?;
                    if bit.is_some() {
                        bail!(
                            "{}「{}」应为寄存器地址（如 40009）: {}",
                            entry.category,
                            entry.label,
                            entry.addr
                        );
                    }
                    let span = parse_span(entry)?;
                    let (desc, tag) = match entry.kind {
                        CommonItemKind::ChamberIndexA => (
                            format!("箱体号A（1～{}）", span),
                            "箱体号A(序号)",
                        ),
                        CommonItemKind::ChamberIndexB => (
                            format!("箱体号B（1～{}）", span),
                            "箱体号B(序号)",
                        ),
                        CommonItemKind::PulseIndexA => (
                            format!("脉冲阀A号（1～{}）", span),
                            "脉冲阀A(序号)",
                        ),
                        CommonItemKind::PulseIndexB => (
                            format!("脉冲阀B号（1～{}）", span),
                            "脉冲阀B(序号)",
                        ),
                        _ => unreachable!(),
                    };
                    let binding = IndexBinding {
                        addr,
                        max_val: span,
                        base: 1,
                    };
                    match entry.kind {
                        CommonItemKind::ChamberIndexA => table.chamber_a_idx = Some(binding),
                        CommonItemKind::ChamberIndexB => table.chamber_b_idx = Some(binding),
                        CommonItemKind::PulseIndexA => table.pulse_a_idx = Some(binding),
                        CommonItemKind::PulseIndexB => table.pulse_b_idx = Some(binding),
                        _ => unreachable!(),
                    }
                    table.effective_rows.push(ParsedRowInfo {
                        desc,
                        tag: tag.to_string(),
                        addr_str: addr.to_string(),
                        is_bitmap: false,
                        note: String::new(),
                    });
                }
            }
        }

        if table.effective_rows.is_empty() {
            bail!("未配置任何有效公共点位，请至少填写一项地址");
        }

        build_dynamic_views(&mut table, BTreeMap::new());

        // 手动配置的项由用户显式填写，应用后默认启用识别出的分组与线圈信号。
        table.reset_selection(true);
        Ok(table)
    }
}

fn parse_span(entry: &CommonConfigEntry) -> Result<u16> {
    let raw = entry.span.trim();
    let n = if raw.is_empty() {
        1
    } else {
        raw.parse::<u16>().map_err(|_| {
            anyhow::anyhow!(
                "{}「{}」数量/范围无效: {}",
                entry.category,
                entry.label,
                entry.span
            )
        })?
    };
    if n == 0 {
        bail!("{}「{}」数量/范围必须大于 0", entry.category, entry.label);
    }
    if n > 64 {
        bail!(
            "{}「{}」数量/范围过大 ({} > 64)",
            entry.category,
            entry.label,
            n
        );
    }
    Ok(n)
}

/// 连续 Bitmap 位映射：支持跨寄存器（如 40032:0 起 24 箱 → 40032:0..15 + 40033:0..7）。
pub fn bitmap_at(base_addr: u16, base_bit: u8, index: u16) -> (u16, u8) {
    let offset = base_bit as u32 + index as u32;
    (
        base_addr.saturating_add((offset / 16) as u16),
        (offset % 16) as u8,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::excel::parse_bms_matrix;

    fn sample_rows() -> Vec<Vec<String>> {
        vec![
            vec!["粉尘".into(), "Int".into(), "40001".into(), "".into()],
            vec!["压力 1".into(), "Int".into(), "40003".into(), "".into()],
            vec!["箱体号A（1～4）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["脉冲阀A号（1～2）".into(), "Int".into(), "40015".into(), "".into()],
            vec!["提升阀1得电信号".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀2得电信号".into(), "Bool".into(), "40020:1".into(), "".into()],
            vec!["提升阀1失电信号".into(), "Bool".into(), "40024:0".into(), "".into()],
            vec!["提升阀2失电信号".into(), "Bool".into(), "40024:1".into(), "".into()],
            vec!["脉冲阀 1".into(), "Bool".into(), "40028:0".into(), "".into()],
            vec!["脉冲阀 2".into(), "Bool".into(), "40028:1".into(), "".into()],
            vec!["左岸箱体号 1".into(), "Bool".into(), "40032:0".into(), "".into()],
            vec!["左岸箱体号 2".into(), "Bool".into(), "40032:1".into(), "".into()],
        ]
    }

    fn all_blank() -> CommonConfig {
        CommonConfig::defaults()
    }

    fn fill(cfg: &mut CommonConfig, id: &str, addr: &str, span: &str) {
        let e = cfg
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .unwrap_or_else(|| panic!("missing entry {}", id));
        e.addr = addr.into();
        e.span = span.into();
    }

    #[test]
    fn test_default_config_is_blank_skeleton() {
        let cfg = all_blank();
        assert!(!cfg.entries.is_empty());
        assert!(
            cfg.entries.iter().all(|e| e.addr.is_empty()),
            "默认手动配置不应预置任何地址"
        );
        assert!(
            cfg.entries.iter().all(|e| e.span.is_empty()),
            "默认手动配置不应预置任何数量"
        );
        let err = cfg.to_table().unwrap_err().to_string();
        assert!(err.contains("未配置任何有效公共点位"), "unexpected: {}", err);
    }

    #[test]
    fn test_blank_manual_config_is_not_applied_as_empty_table() {
        let cfg = all_blank();
        assert!(cfg.to_table().is_err());
    }

    #[test]
    fn test_manual_config_shares_items_with_import() {
        let imported = parse_bms_matrix(&sample_rows(), "sample.xlsx".into()).unwrap();
        let cfg = CommonConfig::from_table(&imported);
        let manual = cfg.to_table().unwrap();

        assert_eq!(
            imported.analogs.iter().map(|a| (a.addr, a.name.clone())).collect::<Vec<_>>(),
            manual.analogs.iter().map(|a| (a.addr, a.name.clone())).collect::<Vec<_>>()
        );
        let round = |m: &BTreeMap<u16, BitBinding>| {
            m.iter()
                .map(|(k, b)| (*k, b.addr, b.bit))
                .collect::<Vec<_>>()
        };
        assert_eq!(round(&imported.poppet_coil_on), round(&manual.poppet_coil_on));
        assert_eq!(round(&imported.poppet_coil_off), round(&manual.poppet_coil_off));
        assert_eq!(round(&imported.pulse_bitmap), round(&manual.pulse_bitmap));
        assert_eq!(round(&imported.left_ch_bitmap), round(&manual.left_ch_bitmap));
        assert_eq!(imported.chamber_a_idx, manual.chamber_a_idx);
        assert_eq!(imported.pulse_a_idx, manual.pulse_a_idx);
        assert_eq!(imported.effective_rows.len(), manual.effective_rows.len());

        let keys = |t: &BmsPointTable| {
            t.group_options
                .iter()
                .map(|o| o.key.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(&imported), keys(&manual));
        assert_eq!(manual.source_name, "手动配置");
    }

    #[test]
    fn test_manual_filled_items_build_active_table() {
        let mut cfg = all_blank();
        fill(&mut cfg, "analog:dust", "40001", "");
        fill(&mut cfg, "poppet:coil_on", "40020:0", "12");
        fill(&mut cfg, "poppet:coil_off", "40024:0", "12");
        fill(&mut cfg, "pulse:bitmap", "40028:0", "13");
        fill(&mut cfg, "index:chamber_a", "40009", "24");
        fill(&mut cfg, "index:pulse_a", "40015", "13");
        let table = cfg.to_table().unwrap();

        assert!(!table.is_empty());
        assert_eq!(table.poppet_coil_on.len(), 12);
        assert_eq!(table.poppet_coil_off.len(), 12);
        assert_eq!(table.pulse_bitmap.len(), 13);
        assert_eq!(table.left_ch_bitmap.len(), 0, "未填写的项不得凭空生成");
        assert_eq!(table.right_ch_bitmap.len(), 0);
        assert!(table.chamber_a_idx.is_some());
        assert!(table.pulse_a_idx.is_some());
        assert!(table.enabled_groups.contains("poppet"));
        assert!(table.enabled_groups.contains("index-a"));
        assert!(table.enabled_analogs.contains(&40001));
        assert_eq!(table.views.len(), 1);
        assert!(!table.views[0].groups.is_empty());
        assert!(!table.coalesce_read_ranges(8, 120).is_empty());
    }

    #[test]
    fn test_manual_bitmap_crosses_register_boundary() {
        let (addr, bit) = bitmap_at(40032, 0, 16);
        assert_eq!((addr, bit), (40033, 0));
        let (addr, bit) = bitmap_at(40034, 0, 23);
        assert_eq!((addr, bit), (40035, 7));
    }

    #[test]
    fn test_manual_invalid_address_reports_error() {
        let mut cfg = all_blank();
        fill(&mut cfg, "poppet:coil_on", "abc", "12");
        let err = cfg.to_table().unwrap_err().to_string();
        assert!(err.contains("地址无效"), "unexpected error: {}", err);
    }

    #[test]
    fn test_manual_missing_span_reports_error() {
        let mut cfg = all_blank();
        fill(&mut cfg, "poppet:coil_on", "40020:0", "");
        let table = cfg.to_table().unwrap();
        assert_eq!(table.poppet_coil_on.len(), 1);

        fill(&mut cfg, "poppet:coil_on", "40020:0", "0");
        assert!(cfg.to_table().unwrap_err().to_string().contains("大于 0"));
    }

    #[test]
    fn test_selection_reset_differs_between_import_and_manual() {
        let imported = parse_bms_matrix(&sample_rows(), "sample.xlsx".into()).unwrap();
        assert!(imported.enabled_groups.is_empty());

        let mut manual = CommonConfig::from_table(&imported).to_table().unwrap();
        let expected = manual
            .group_options
            .iter()
            .map(|o| o.key.clone())
            .collect::<Vec<_>>();
        assert!(!expected.is_empty());
        for key in &expected {
            assert!(manual.enabled_groups.contains(key));
        }
        assert_eq!(manual.enabled_signals.len(), 2);

        // 导入路径保持原有行为：仅列出候选分组
        manual.reset_selection(false);
        assert!(manual.enabled_groups.is_empty());
        assert!(manual.views[0].groups.is_empty());
        manual.reset_selection(true);
        for key in &expected {
            assert!(manual.enabled_groups.contains(key));
        }
        assert!(!manual.views[0].groups.is_empty());
    }

    #[test]
    fn test_roundtrip_preserves_non_contiguous_bitmap_and_status_bits() {
        let rows = vec![
            vec!["除尘器运行状态".into(), "Bool".into(), "40019:0".into(), "".into()],
            vec!["提升阀1得电信号".into(), "Bool".into(), "40020:0".into(), "".into()],
            // 跳过 40020:1（备用位），2# 箱落在 40020:2
            vec!["提升阀2得电信号".into(), "Bool".into(), "40020:2".into(), "".into()],
        ];
        let imported = parse_bms_matrix(&rows, "sparse.xlsx".into()).unwrap();
        let cfg = CommonConfig::from_table(&imported);
        let manual = cfg.to_table().unwrap();

        assert_eq!(manual.status_bits.len(), 1);
        assert_eq!(manual.status_bits[0].addr, 40019);
        assert_eq!(manual.poppet_coil_on.get(&1).unwrap().bit, 0);
        assert_eq!(
            manual.poppet_coil_on.get(&2).unwrap().bit,
            2,
            "未修改地址时必须保留非连续位映射，不得改写为连续位"
        );
    }
}
