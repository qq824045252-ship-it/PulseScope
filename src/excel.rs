use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use calamine::{Data, Reader, open_workbook_auto};
use rust_xlsxwriter::{Format, Workbook};

use crate::model::{
    AnalogChannel, BitBinding, BmsPointTable, ChamberSource, GroupOption, GroupSpec,
    IndexBinding, ParsedRowInfo, PulseSource, ReadRange, ViewSpec,
};

/// 解析单个地址单元格，兼容 `40009`、`40020:0`、`40028：0`、`40028.0`
pub fn parse_address_cell(raw: &str) -> Option<(u16, Option<u8>)> {
    let cleaned = raw.trim().replace('：', ":").replace('.', ":");
    if cleaned.is_empty() {
        return None;
    }
    if let Some((addr_s, bit_s)) = cleaned.split_once(':') {
        let addr = addr_s.trim().parse::<u16>().ok()?;
        let bit = bit_s.trim().parse::<u8>().ok()?;
        if bit < 16 {
            Some((addr, Some(bit)))
        } else {
            None
        }
    } else {
        let addr = cleaned.parse::<u16>().ok()?;
        Some((addr, None))
    }
}

fn extract_first_u16(s: &str) -> Option<u16> {
    let mut digits = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse::<u16>().ok()
}

fn extract_last_u16(s: &str) -> Option<u16> {
    let mut nums = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(n) = cur.parse::<u16>() {
                nums.push(n);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(n) = cur.parse::<u16>() {
            nums.push(n);
        }
    }
    nums.last().copied()
}

fn extract_range_max(s: &str, default_max: u16) -> u16 {
    let normalized = s.replace('～', "-").replace('~', "-");
    if let Some((_, right)) = normalized.split_once('-') {
        if let Some(n) = extract_first_u16(right) {
            return n;
        }
    }
    default_max
}

fn cell_to_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_string(),
        Data::Int(v) => v.to_string(),
        Data::Float(f) => {
            if f.fract().abs() < f64::EPSILON {
                format!("{}", *f as i64)
            } else {
                f.to_string()
            }
        }
        Data::Bool(b) => b.to_string(),
        _ => cell.to_string().trim().to_string(),
    }
}

/// 从真实 Excel 文件（`.xlsx` / `.xls`）加载点位表，并动态生成视图与分组
pub fn load_bms_excel(path: &Path) -> Result<BmsPointTable> {
    let mut wb = open_workbook_auto(path)
        .with_context(|| format!("无法打开 Excel 文件: {}", path.display()))?;
    let sheet_name = wb
        .sheet_names()
        .first()
        .cloned()
        .context("Excel 工作簿为空")?;
    let range = wb
        .worksheet_range(&sheet_name)
        .with_context(|| format!("无法读取工作表: {}", sheet_name))?;

    let rows: Vec<Vec<String>> = range
        .rows()
        .map(|row| row.iter().map(cell_to_string).collect())
        .collect();

    let source_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "imported.xlsx".to_string());

    parse_bms_matrix(&rows, source_name)
}

/// 导出标准 `BMS 通讯地址表` `.xlsx` 模板
pub fn export_bms_template_xlsx(table: &BmsPointTable, out_path: &Path) -> Result<()> {
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.set_name("BMS 通讯地址表")?;

    let header_fmt = Format::new().set_bold();
    ws.write_string_with_format(1, 1, "BMS通讯地址表", &header_fmt)?;
    for (col, title) in ["点位描述", "数据类型", "MODBUS 地址", "备注"]
        .iter()
        .enumerate()
    {
        ws.write_string_with_format(2, (col + 1) as u16, *title, &header_fmt)?;
    }

    for (idx, row) in table.effective_rows.iter().enumerate() {
        let r = (idx + 3) as u32;
        ws.write_string(r, 1, &row.desc)?;
        ws.write_string(r, 2, if row.is_bitmap { "Bool" } else { "Int" })?;
        ws.write_string(r, 3, &row.addr_str)?;
        ws.write_string(r, 4, &row.note)?;
    }

    ws.set_column_width(1, 24)?;
    ws.set_column_width(2, 10)?;
    ws.set_column_width(3, 14)?;
    ws.set_column_width(4, 18)?;

    wb.save(out_path)
        .with_context(|| format!("写入 Excel 模板失败: {}", out_path.display()))?;
    Ok(())
}

/// 核心矩阵解析器：将任意点表行解析并自动推导动态视图 `table.views`
pub fn parse_bms_matrix(matrix: &[Vec<String>], source_name: String) -> Result<BmsPointTable> {
    let mut table = BmsPointTable {
        source_name,
        ..Default::default()
    };
    let mut generic_ch_bitmap: BTreeMap<u16, BitBinding> = BTreeMap::new();

    for raw_row in matrix {
        let mut cols: Vec<&str> = raw_row.iter().map(|s| s.trim()).collect();
        while cols.first().is_some_and(|c| c.is_empty()) {
            cols.remove(0);
        }
        if cols.len() < 2 {
            continue;
        }

        let desc = cols[0];
        if desc.is_empty()
            || desc.contains("点位描述")
            || desc.contains("通讯地址表")
            || desc.starts_with("备注")
            || desc == "备用"
            || desc.contains("设定")
        {
            continue;
        }

        let mut parsed_addr = cols.get(2).and_then(|s| parse_address_cell(s));
        let mut note = cols.get(3).copied().unwrap_or("").to_string();
        if parsed_addr.is_none() {
            for idx in 1..cols.len() {
                if let Some((a, b)) = parse_address_cell(cols[idx]) {
                    if a >= 30000 {
                        parsed_addr = Some((a, b));
                        note = cols.get(idx + 1).copied().unwrap_or("").to_string();
                        break;
                    }
                }
            }
        }

        let Some((addr, bit_opt)) = parsed_addr else {
            continue;
        };

        let idx_num = extract_last_u16(desc).unwrap_or(0);
        let mut tag = "其他";

        if bit_opt.is_none()
            && (desc.contains("粉尘")
                || desc.contains("静电")
                || desc.contains("压力")
                || desc.contains("压差")
                || desc.contains("温度")
                || desc.contains("电流"))
        {
            tag = "工艺模拟量";
            table.analogs.push(AnalogChannel {
                name: desc.to_string(),
                addr,
                note: note.clone(),
            });
        } else if let Some(bit) = bit_opt {
            let bind = BitBinding {
                addr,
                bit,
                polarity_high: true,
                desc: desc.to_string(),
            };
            if desc.contains("运行") || desc.contains("除尘器状态") || desc.contains("清灰允许") {
                tag = "除尘器状态";
                table.status_bits.push(bind);
            } else if desc.contains("提升阀") && desc.contains("下压") {
                tag = "提升阀下压(命令)";
                if idx_num > 0 {
                    table.poppet_cmd_down.insert(idx_num, bind);
                }
            } else if desc.contains("提升阀") && desc.contains("上拉") {
                tag = "提升阀上拉(命令)";
                if idx_num > 0 {
                    table.poppet_cmd_up.insert(idx_num, bind);
                }
            } else if desc.contains("提升阀") && desc.contains("得电") {
                tag = "提升阀得电(线圈)";
                if idx_num > 0 {
                    table.poppet_coil_on.insert(idx_num, bind);
                }
            } else if desc.contains("提升阀") && desc.contains("失电") {
                tag = "提升阀失电(线圈)";
                if idx_num > 0 {
                    table.poppet_coil_off.insert(idx_num, bind);
                }
            } else if desc.contains("提升阀") && (desc.contains("关到位") || desc.contains("下限")) {
                tag = "提升阀关到位(限位)";
                if idx_num > 0 {
                    table.poppet_limit_close.insert(idx_num, bind);
                }
            } else if desc.contains("提升阀") && (desc.contains("开到位") || desc.contains("上限")) {
                tag = "提升阀开到位(限位)";
                if idx_num > 0 {
                    table.poppet_limit_open.insert(idx_num, bind);
                }
            } else if desc.contains("左岸") && (desc.contains("箱体") || desc.contains("仓")) {
                tag = "左岸箱体(Bitmap)";
                if idx_num > 0 {
                    table.left_ch_bitmap.insert(idx_num, bind);
                }
            } else if desc.contains("右岸") && (desc.contains("箱体") || desc.contains("仓")) {
                tag = "右岸箱体(Bitmap)";
                if idx_num > 0 {
                    table.right_ch_bitmap.insert(idx_num, bind);
                }
            } else if desc.contains("脉冲阀") {
                tag = "脉冲阀(Bitmap)";
                if idx_num > 0 {
                    table.pulse_bitmap.insert(idx_num, bind);
                }
            } else if desc.contains("箱体") || desc.contains("仓室") {
                tag = "箱体(Bitmap)";
                if idx_num > 0 {
                    generic_ch_bitmap.insert(idx_num, bind);
                }
            }
        } else if desc.contains("箱体号A") || desc.contains("箱体A") {
            tag = "箱体号A(序号)";
            table.chamber_a_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 12),
                base: 1,
            });
        } else if desc.contains("箱体号B") || desc.contains("箱体B") {
            tag = "箱体号B(序号)";
            table.chamber_b_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 12),
                base: 1,
            });
        } else if desc.contains("箱体号") {
            tag = "箱体号(序号)";
            table.chamber_a_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 12),
                base: 1,
            });
        } else if desc.contains("脉冲阀A") {
            tag = "脉冲阀A(序号)";
            table.pulse_a_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 13),
                base: 1,
            });
        } else if desc.contains("脉冲阀B") {
            tag = "脉冲阀B(序号)";
            table.pulse_b_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 13),
                base: 1,
            });
        } else if desc.contains("脉冲阀") {
            tag = "脉冲阀(序号)";
            table.pulse_a_idx = Some(IndexBinding {
                addr,
                max_val: extract_range_max(desc, 13),
                base: 1,
            });
        }

        if tag != "其他" {
            let addr_str = match bit_opt {
                Some(b) => format!("{}:{}", addr, b),
                None => addr.to_string(),
            };
            table.effective_rows.push(ParsedRowInfo {
                desc: desc.to_string(),
                tag: tag.to_string(),
                addr_str,
                is_bitmap: bit_opt.is_some(),
                note,
            });
        }
    }

    if table.effective_rows.is_empty() {
        bail!("未在工作表中解析到有效 Modbus Holding Register 点位");
    }

    build_dynamic_views(&mut table, generic_ch_bitmap);
    Ok(table)
}

/// 根据实际解析出的点位，动态组装单一数据驱动视图（不预设任何自带视图/配置）
///
/// 该函数同时被 Excel 导入解析 (`parse_bms_matrix`) 与手动公共配置构建
/// (`point_config::CommonConfig::to_table`) 共用，保证两条路径生成完全一致的点表结构。
pub fn build_dynamic_views(table: &mut BmsPointTable, generic_ch_bitmap: BTreeMap<u16, BitBinding>) {
    table.views.clear();
    table.group_options.clear();

    let name = |base: &str, n: u16, m: u16| -> String {
        if m > 0 {
            format!("{} · {}箱×{}阀", base, n, m)
        } else {
            format!("{} · {}箱", base, n)
        }
    };

    // 提升阀候选分组（仅当点表里解析到提升阀线圈/限位/命令信号）
    if table.has_poppet_coil()
        || table.has_poppet_limit()
        || !table.poppet_cmd_down.is_empty()
        || !table.poppet_cmd_up.is_empty()
    {
        let n = table
            .poppet_coil_on
            .keys()
            .chain(table.poppet_coil_off.keys())
            .chain(table.poppet_limit_open.keys())
            .chain(table.poppet_limit_close.keys())
            .chain(table.poppet_cmd_down.keys())
            .chain(table.poppet_cmd_up.keys())
            .copied()
            .max()
            .unwrap_or(1);
        let (pulse_src, m) = if table.pulse_bitmap.is_empty() {
            (PulseSource::None, 0)
        } else {
            let m = table.pulse_bitmap.keys().copied().max().unwrap_or(1);
            (PulseSource::SharedBitmap(table.pulse_bitmap.clone()), m)
        };
        table.group_options.push(GroupOption {
            key: "poppet".into(),
            group: GroupSpec {
                name: name("提升阀", n, m),
                chamber_count: n,
                valve_count: m,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::PoppetBitmap {
                    coil_on: table.poppet_coil_on.clone(),
                    coil_off: table.poppet_coil_off.clone(),
                    limit_open: table.poppet_limit_open.clone(),
                    limit_close: table.poppet_limit_close.clone(),
                    cmd_down: table.poppet_cmd_down.clone(),
                    cmd_up: table.poppet_cmd_up.clone(),
                },
                pulse_source: pulse_src,
            },
        });
    }

    // 箱体序号候选分组（A/B 各自独立的脉冲阀序号，不跨组借用；
    // 若点表未提供序号脉冲阀，则回退为实际信号里的共用脉冲阀 Bitmap）
    if let Some(ca) = &table.chamber_a_idx {
        let (p_src, m) = match &table.pulse_a_idx {
            Some(pa) => (PulseSource::SharedIndex(pa.clone()), pa.max_val.max(1)),
            None if !table.pulse_bitmap.is_empty() => {
                let m = table.pulse_bitmap.keys().copied().max().unwrap_or(1);
                (PulseSource::SharedBitmap(table.pulse_bitmap.clone()), m)
            }
            None => (PulseSource::None, 0),
        };
        let n = ca.max_val.max(1);
        table.group_options.push(GroupOption {
            key: "index-a".into(),
            group: GroupSpec {
                name: name("A列箱体", n, m),
                chamber_count: n,
                valve_count: m,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::OnlineIndex(ca.clone()),
                pulse_source: p_src,
            },
        });
    }
    if let Some(cb) = &table.chamber_b_idx {
        let (p_src, m) = match &table.pulse_b_idx {
            Some(pb) => (PulseSource::SharedIndex(pb.clone()), pb.max_val.max(1)),
            None if !table.pulse_bitmap.is_empty() => {
                let m = table.pulse_bitmap.keys().copied().max().unwrap_or(1);
                (PulseSource::SharedBitmap(table.pulse_bitmap.clone()), m)
            }
            None => (PulseSource::None, 0),
        };
        let n = cb.max_val.max(1);
        table.group_options.push(GroupOption {
            key: "index-b".into(),
            group: GroupSpec {
                name: name("B列箱体", n, m),
                chamber_count: n,
                valve_count: m,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::OnlineIndex(cb.clone()),
                pulse_source: p_src,
            },
        });
    }

    // 箱体 Bitmap 候选分组（没有配套脉冲阀点位时不关联脉冲阀，不凭空借用不相关的 Bitmap）
    if !table.left_ch_bitmap.is_empty() {
        let n = table.left_ch_bitmap.keys().copied().max().unwrap_or(1);
        table.group_options.push(GroupOption {
            key: "left".into(),
            group: GroupSpec {
                name: name("左岸箱体", n, 0),
                chamber_count: n,
                valve_count: 0,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::OnlineBitmap(table.left_ch_bitmap.clone()),
                pulse_source: PulseSource::None,
            },
        });
    }
    if !table.right_ch_bitmap.is_empty() {
        let n = table.right_ch_bitmap.keys().copied().max().unwrap_or(1);
        table.group_options.push(GroupOption {
            key: "right".into(),
            group: GroupSpec {
                name: name("右岸箱体", n, 0),
                chamber_count: n,
                valve_count: 0,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::OnlineBitmap(table.right_ch_bitmap.clone()),
                pulse_source: PulseSource::None,
            },
        });
    }
    if !generic_ch_bitmap.is_empty() {
        let n = generic_ch_bitmap.keys().copied().max().unwrap_or(1);
        table.group_options.push(GroupOption {
            key: "generic".into(),
            group: GroupSpec {
                name: name("箱体", n, 0),
                chamber_count: n,
                valve_count: 0,
                poppet_polarity: table.poppet_polarity,
                mismatch_timeout_ms: 0,
                chamber_source: ChamberSource::OnlineBitmap(generic_ch_bitmap),
                pulse_source: PulseSource::None,
            },
        });
    }

    table.refresh_dynamic_views();
}

impl BmsPointTable {
    /// 根据用户勾选的实际使用分组刷新主视图（点表仅作为候选点位列，不默认全部启用）
    pub fn refresh_dynamic_views(&mut self) {
        let mut groups: Vec<GroupSpec> = Vec::new();
        for opt in &self.group_options {
            if !self.enabled_groups.contains(&opt.key) {
                continue;
            }
            let mut g = opt.group.clone();
            if let ChamberSource::PoppetBitmap {
                coil_on,
                coil_off,
                limit_open,
                limit_close,
                cmd_down,
                cmd_up,
            } = &mut g.chamber_source
            {
                let (on_key, off_key) = crate::model::poppet_signal_keys(&opt.key);
                if !self.enabled_signals.contains(&on_key) {
                    coil_on.clear();
                }
                if !self.enabled_signals.contains(&off_key) {
                    coil_off.clear();
                }
                let has_any = !coil_on.is_empty()
                    || !coil_off.is_empty()
                    || !limit_open.is_empty()
                    || !limit_close.is_empty()
                    || !cmd_down.is_empty()
                    || !cmd_up.is_empty();
                if !has_any {
                    continue;
                }
                // 仅旧统一 `poppet` 分组改写成汇总名；向导生成的 lane-1 / lane-2 等
                // 分组保留用户自定义通道名，避免开关信号后被覆盖成相同名称。
                if opt.key == "poppet" {
                    let n = g.chamber_count;
                    let m = g.valve_count;
                    g.name = if m > 0 {
                        format!("提升阀 · {}箱×{}阀", n, m)
                    } else {
                        format!("提升阀 · {}箱", n)
                    };
                }
            }
            groups.push(g);
        }
        let label = if groups.is_empty() {
            format!(
                "未选择使用分组 ({} 点候选)",
                self.group_options.len()
            )
        } else {
            format!("点表数据 · {}组", groups.len())
        };
        // 保留现有视图 id（如向导生成的 "wizard"），否则开关信号后会被重置为
        // "point-table"，导致向导视图的顶部引导条重新弹出。
        let view_id = self
            .views
            .first()
            .map(|v| v.id.clone())
            .unwrap_or_else(|| "point-table".to_string());
        self.views = vec![ViewSpec {
            id: view_id,
            label,
            groups,
        }];
    }

    pub fn set_group_enabled(&mut self, key: &str, enabled: bool) {
        let (on_key, off_key) = crate::model::poppet_signal_keys(key);
        let is_poppet_group = self.group_options.iter().any(|o| {
            o.key == key && matches!(o.group.chamber_source, ChamberSource::PoppetBitmap { .. })
        });
        if is_poppet_group {
            for sig in [on_key.as_str(), off_key.as_str()] {
                if enabled {
                    self.enabled_signals.insert(sig.to_string());
                } else {
                    self.enabled_signals.remove(sig);
                }
            }
        }
        if enabled {
            self.enabled_groups.insert(key.to_string());
        } else {
            self.enabled_groups.remove(key);
        }
        self.refresh_dynamic_views();
    }

    pub fn set_analog_enabled(&mut self, addr: u16, enabled: bool) {
        if enabled {
            self.enabled_analogs.insert(addr);
        } else {
            self.enabled_analogs.remove(&addr);
        }
    }

    pub fn set_signal_enabled(&mut self, signal: &str, enabled: bool) {
        // 解析信号所属分组 key：`poppet_on` / `poppet_off` 属于旧 `poppet` 分组，
        // `<group_key>:poppet_on` / `<group_key>:poppet_off` 属于对应分组（如向导的 `lane-1`）。
        let group_key = if signal == "poppet_on" || signal == "poppet_off" {
            "poppet".to_string()
        } else if let Some(gk) = signal
            .strip_suffix(":poppet_on")
            .or_else(|| signal.strip_suffix(":poppet_off"))
        {
            gk.to_string()
        } else {
            if enabled {
                self.enabled_signals.insert(signal.to_string());
            } else {
                self.enabled_signals.remove(signal);
            }
            self.refresh_dynamic_views();
            return;
        };
        let (on_key, off_key) = crate::model::poppet_signal_keys(&group_key);
        if enabled {
            self.enabled_signals.insert(signal.to_string());
            self.enabled_groups.insert(group_key.clone());
        } else {
            self.enabled_signals.remove(signal);
            let any_on = self.enabled_signals.contains(&on_key)
                || self.enabled_signals.contains(&off_key);
            let has_other = self.group_options.iter().any(|o| {
                o.key == group_key
                    && match &o.group.chamber_source {
                        ChamberSource::PoppetBitmap {
                            limit_open,
                            limit_close,
                            cmd_down,
                            cmd_up,
                            ..
                        } => {
                            !limit_open.is_empty()
                                || !limit_close.is_empty()
                                || !cmd_down.is_empty()
                                || !cmd_up.is_empty()
                        }
                        _ => false,
                    }
            });
            if !any_on && !has_other {
                self.enabled_groups.remove(&group_key);
            }
        }
        self.refresh_dynamic_views();
    }

    /// 根据当前点表重置实际使用分组 / 信号 / 模拟量的默认勾选状态。
    ///
    /// 默认全部启用（`enable_all_groups = true`）：导入标准表或手动配置应用后，
    /// 识别出的全部分组、线圈信号与模拟量都会立即参与监控与波形，
    /// 现场不用的分组再由用户在诊断抽屉「点表」中关闭。
    pub fn reset_selection(&mut self, enable_all_groups: bool) {
        self.enabled_groups.clear();
        self.enabled_signals.clear();
        self.enabled_analogs.clear();
        if enable_all_groups {
            let keys: Vec<String> = self
                .group_options
                .iter()
                .map(|opt| opt.key.clone())
                .collect();
            for key in keys {
                self.enabled_groups.insert(key.clone());
                if let Some(opt) = self.group_options.iter().find(|o| o.key == key) {
                    if let ChamberSource::PoppetBitmap {
                        coil_on, coil_off, ..
                    } = &opt.group.chamber_source
                    {
                        let (on_key, off_key) = crate::model::poppet_signal_keys(&key);
                        if !coil_on.is_empty() {
                            self.enabled_signals.insert(on_key);
                        }
                        if !coil_off.is_empty() {
                            self.enabled_signals.insert(off_key);
                        }
                    }
                }
            }
            for a in &self.analogs {
                self.enabled_analogs.insert(a.addr);
            }
        }
        self.refresh_dynamic_views();
    }

    /// 自动将所有有效点位的 40001-based 地址合并为连续 FC03 读段（减少 Modbus 轮询往返）
    /// 使用全部分组候选（含未勾选分组）的地址，确保运行中勾选分组也能立即读到数据。
    pub fn coalesce_read_ranges(&self, max_gap: u16, max_words: u16) -> Vec<ReadRange> {
        crate::model::coalesce_addr_set(self.all_addresses(), max_gap, max_words)
    }

    /// 收集点表中全部 40001-based 寄存器地址（模拟量、状态位、全部分组候选）。
    pub fn all_addresses(&self) -> BTreeSet<u16> {
        let mut addrs = BTreeSet::new();
        for a in &self.analogs {
            addrs.insert(a.addr);
        }
        for b in &self.status_bits {
            addrs.insert(b.addr);
        }
        for opt in &self.group_options {
            let g = &opt.group;
            match &g.chamber_source {
                ChamberSource::PoppetBitmap {
                    coil_on,
                    coil_off,
                    limit_open,
                    limit_close,
                    cmd_down,
                    cmd_up,
                } => {
                    for b in coil_on
                        .values()
                        .chain(coil_off.values())
                        .chain(limit_open.values())
                        .chain(limit_close.values())
                        .chain(cmd_down.values())
                        .chain(cmd_up.values())
                    {
                        addrs.insert(b.addr);
                    }
                }
                ChamberSource::OnlineBitmap(m) => {
                    for b in m.values() {
                        addrs.insert(b.addr);
                    }
                }
                ChamberSource::OnlineIndex(i) => {
                    addrs.insert(i.addr);
                }
            }
            match &g.pulse_source {
                PulseSource::SharedBitmap(m) => {
                    for b in m.values() {
                        addrs.insert(b.addr);
                    }
                }
                PulseSource::SharedIndex(i) => {
                    addrs.insert(i.addr);
                }
                PulseSource::MatrixBitmap(m) => {
                    for b in m.values() {
                        addrs.insert(b.addr);
                    }
                }
                PulseSource::None => {}
            }
        }
        addrs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_address_variants() {
        assert_eq!(parse_address_cell("40001"), Some((40001, None)));
        assert_eq!(parse_address_cell("40020:0"), Some((40020, Some(0))));
        assert_eq!(parse_address_cell("40028：12"), Some((40028, Some(12))));
        assert_eq!(parse_address_cell("40032.15"), Some((40032, Some(15))));
        assert_eq!(parse_address_cell("40020:16"), None);
    }

    #[test]
    fn test_dynamic_views_from_custom_table() {
        let rows = vec![
            vec!["压差".into(), "Int".into(), "40001".into(), "".into()],
            vec!["提升阀1下限位".into(), "Bool".into(), "40010:0".into(), "".into()],
            vec!["提升阀1上限位".into(), "Bool".into(), "40011:0".into(), "".into()],
            vec!["提升阀2下限位".into(), "Bool".into(), "40010:1".into(), "".into()],
            vec!["提升阀2上限位".into(), "Bool".into(), "40011:1".into(), "".into()],
            vec!["脉冲阀1".into(), "Bool".into(), "40012:0".into(), "".into()],
            vec!["脉冲阀2".into(), "Bool".into(), "40012:1".into(), "".into()],
            vec!["脉冲阀3".into(), "Bool".into(), "40012:2".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "custom.xlsx".into()).unwrap();
        assert_eq!(tbl.views.len(), 1);
        assert!(tbl.views[0].groups.is_empty(), "点表候选分组不应默认全部启用");
        assert_eq!(tbl.group_options.len(), 1);
        tbl.set_group_enabled("poppet", true);
        assert_eq!(tbl.views[0].groups[0].chamber_count, 2);
        assert_eq!(tbl.views[0].groups[0].valve_count, 3);
        assert_eq!(tbl.analogs.len(), 1);
        assert_eq!(tbl.poppet_limit_close.len(), 2);
        assert_eq!(tbl.poppet_limit_open.len(), 2);
        assert!(tbl.poppet_coil_on.is_empty());
        assert!(tbl.poppet_coil_off.is_empty());
    }

    #[test]
    fn test_combined_table_single_view_no_presets() {
        let rows = vec![
            vec!["粉尘".into(), "Int".into(), "40001".into(), "".into()],
            vec!["箱体号A（1～12）".into(), "Int".into(), "40009".into(), "".into()],
            vec!["箱体号B（1～12）".into(), "Int".into(), "40011".into(), "".into()],
            vec!["脉冲阀A号（1～13）".into(), "Int".into(), "40015".into(), "".into()],
            vec!["脉冲阀B号（1～13）".into(), "Int".into(), "40017".into(), "".into()],
            vec!["箱体号A提升阀1得电信号".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["脉冲阀 1".into(), "Bool".into(), "40028:0".into(), "".into()],
            vec!["左岸箱体号1".into(), "Bool".into(), "40032:0".into(), "".into()],
            vec!["右岸箱体号1".into(), "Bool".into(), "40034:0".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "combined.xlsx".into()).unwrap();
        assert_eq!(tbl.views.len(), 1, "不应再拆成多个自带配置视图");
        assert_eq!(tbl.group_options.len(), 5);
        assert!(tbl.views[0].groups.is_empty());
        let keys: Vec<String> = tbl.group_options.iter().map(|o| o.key.clone()).collect();
        for key in keys {
            tbl.set_group_enabled(&key, true);
        }
        assert_eq!(tbl.views[0].groups.len(), 5);
        assert_eq!(tbl.analogs.len(), 1);
        // 左右岸 Bitmap 没有配套脉冲阀点位，不应凭空关联 13 个脉冲阀
        let left = tbl.views[0].groups.iter().find(|g| g.name.starts_with("左岸箱体")).unwrap();
        assert_eq!(left.valve_count, 0);
        let poppet = tbl.views[0].groups.iter().find(|g| g.name.starts_with("提升阀")).unwrap();
        assert_eq!(poppet.valve_count, 1);
    }

    #[test]
    fn test_poppet_coil_signal_selectable() {
        let rows = vec![
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
        ];
        let mut tbl = parse_bms_matrix(&rows, "coil.xlsx".into()).unwrap();
        tbl.set_signal_enabled("poppet_on", true);
        assert_eq!(tbl.views[0].groups.len(), 1);
        match &tbl.views[0].groups[0].chamber_source {
            ChamberSource::PoppetBitmap { coil_on, coil_off, .. } => {
                assert_eq!(coil_on.len(), 1);
                assert!(coil_off.is_empty());
            }
            _ => panic!("应为提升阀分组"),
        }
        tbl.set_signal_enabled("poppet_on", false);
        assert!(tbl.views[0].groups.is_empty());
        tbl.set_signal_enabled("poppet_off", true);
        assert_eq!(tbl.views[0].groups.len(), 1);
    }

    #[test]
    fn test_poppet_coil_and_limit_independent() {
        let rows = vec![
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
            vec!["提升阀1开到位".into(), "Bool".into(), "40022:0".into(), "".into()],
            vec!["提升阀1关到位".into(), "Bool".into(), "40023:0".into(), "".into()],
        ];
        let tbl = parse_bms_matrix(&rows, "dual_poppet.xlsx".into()).unwrap();
        assert_eq!(tbl.poppet_coil_on.get(&1).unwrap().addr, 40020);
        assert_eq!(tbl.poppet_coil_off.get(&1).unwrap().addr, 40021);
        assert_eq!(tbl.poppet_limit_open.get(&1).unwrap().addr, 40022);
        assert_eq!(tbl.poppet_limit_close.get(&1).unwrap().addr, 40023);
    }

    #[test]
    fn test_signal_toggle_preserves_lane_names_and_view_id() {
        let mut prof = crate::wizard::WizardProfile::default_single();
        prof.set_lane_count(2);
        prof.uniform_mode = false;
        prof.lanes[0].mode = crate::wizard::CleaningMode::Offline;
        prof.lanes[0].name = "A 路".into();
        prof.lanes[0].poppet_action_kind = crate::wizard::PoppetActionKind::SingleBit;
        prof.lanes[0].poppet_on_addr = "40020:0".into();
        prof.lanes[0].pulse_addr = "40028:0".into();
        prof.lanes[1].mode = crate::wizard::CleaningMode::Offline;
        prof.lanes[1].name = "B 路".into();
        prof.lanes[1].poppet_action_kind = crate::wizard::PoppetActionKind::SingleBit;
        prof.lanes[1].poppet_on_addr = "40024:0".into();
        prof.lanes[1].pulse_addr = "40032:0".into();
        let (mut tbl, _) = prof.to_point_table(None).unwrap();
        assert_eq!(tbl.views[0].id, "wizard");
        let names_before: Vec<String> = tbl.views[0].groups.iter().map(|g| g.name.clone()).collect();
        assert!(names_before[0].starts_with("A 路 (离线)"));
        assert!(names_before[1].starts_with("B 路 (离线)"));

        // 开关任一 lane 的线圈信号后，两路名称与视图 id 都不应被覆盖
        tbl.set_signal_enabled("lane-1:poppet_on", false);
        tbl.set_signal_enabled("lane-1:poppet_on", true);
        tbl.set_group_enabled("lane-2", false);
        tbl.set_group_enabled("lane-2", true);
        assert_eq!(tbl.views[0].id, "wizard");
        let names_after: Vec<String> = tbl.views[0].groups.iter().map(|g| g.name.clone()).collect();
        assert_eq!(names_after, names_before);
    }
}
