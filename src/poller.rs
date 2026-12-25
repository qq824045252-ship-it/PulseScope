use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Local;
use tokio::sync::mpsc;
use tokio_modbus::prelude::*;
use tokio_serial::{DataBits, Parity, StopBits};

use crate::decoder::{decode_frame_at, probe_frame_at};
use crate::model::{
    BmsPointTable, ConnState, DecodedFrame, RegisterMap, SerialDataBits, SerialParity,
    SerialStopBits, SourceConfig,
};
use crate::recorder::{RecHeader, RecWriter, format_reg_range_label};

/// 原始寄存器抽屉默认起始地址（40001-based Holding Register）
pub const RAW_SCAN_START: u16 = 40001;
/// 原始寄存器抽屉默认读取个数：40001..=40031（共 31 个，覆盖 40001-40031）
pub const RAW_SCAN_DEFAULT_COUNT: u16 = 31;
/// 原始寄存器抽屉最大支持读取个数：40001..=40301（共 301 个）
pub const RAW_SCAN_MAX_COUNT: u16 = 301;

#[derive(Debug)]
pub enum PollerCmd {
    Connect(SourceConfig),
    Disconnect,
    SetTable(BmsPointTable),
    /// 仅更新点表启用状态（不重置寄存器缓存与采样计数，避免曲线被清空重画）
    UpdateTable(BmsPointTable),
    /// 配置引导临时只读探测地址集（40001-based）：与已应用点表合并读取，
    /// 关闭引导时传空集清空；不改变已应用点表与解码视图。
    SetProbeAddrs(Vec<u16>),
    /// 原始寄存器连续读取范围 `(start_addr, count)`（如 `(40001, 31)` 表示 40001..=40031，最大 301 词）。
    /// 与已应用点表合并读取，单段失败不影响主点表轮询；传 `None` 关闭原始扫描。
    SetRawScan(Option<(u16, u16)>),
    SetViewIdx(usize),
    SetPaused(bool),
    SetAllowLiveWrite(bool),
    ManualFlipBit { addr: u16, bit: u8 },
    ManualWriteWord { addr: u16, val: u16 },
    StartRecording { path: PathBuf, header: RecHeader },
    StopRecording,
}

#[derive(Debug, Clone)]
pub enum PollerEvent {
    Frame(DecodedFrame),
    ConnState(ConnState, String),
    Status(String),
    Error(String),
    RecStatus {
        active: bool,
        frames: u64,
        duration_ms: u64,
        range_label: String,
        path: Option<PathBuf>,
    },
}

/// 枚举本机可用串口（用于 Modbus RTU 配置）
pub fn list_serial_ports() -> Vec<String> {
    tokio_serial::available_ports()
        .map(|ports| ports.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default()
}

pub fn spawn_poller(
    initial_table: BmsPointTable,
) -> (
    mpsc::UnboundedSender<PollerCmd>,
    mpsc::UnboundedReceiver<PollerEvent>,
) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PollerCmd>();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel::<PollerEvent>();

    std::thread::Builder::new()
        .name("pulse-scope-poller".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("failed to start tokio runtime");

            rt.block_on(async move {
                let mut table = initial_table;
                let mut view_idx: usize = 0;
                let mut source = SourceConfig::Disconnected;
                let mut paused = false;
                let mut allow_live_write = false;
                let mut tick: u64 = 0;
                let mut regs = RegisterMap::new();
                let mut prev_regs = RegisterMap::new();
                let mut live_ctx: Option<tokio_modbus::client::Context> = None;
                // 配置引导临时探测地址集（40001-based），与已应用点表合并读取
                let mut probe_addrs: BTreeSet<u16> = BTreeSet::new();
                // 原始寄存器抽屉连续读取范围（默认 None，由 UI 启动后按需开启 40001..=40031）
                let mut raw_scan: Option<(u16, u16)> = None;
                // 进程内单调采样时钟起点
                let session_start = Instant::now();
                // 录制状态：(writer, 录制起点, 路径)
                let mut rec_state: Option<(RecWriter, Instant, PathBuf)> = None;
                let mut rec_force_keyframe = false;

                loop {
                    let poll_ms = match &source {
                        SourceConfig::Disconnected => 300,
                        SourceConfig::ModbusTcp { poll_ms, .. }
                        | SourceConfig::ModbusRtu { poll_ms, .. } => (*poll_ms).max(50),
                    };

                    tokio::select! {
                        Some(cmd) = cmd_rx.recv() => {
                            match cmd {
                                PollerCmd::Connect(next) => {
                                    live_ctx = None;
                                    paused = false;
                                    source = next;
                                    let _ = ev_tx.send(PollerEvent::ConnState(
                                        ConnState::Connecting,
                                        format!("正在连接 {} ...", source.summary()),
                                    ));
                                }
                                PollerCmd::Disconnect => {
                                    live_ctx = None;
                                    source = SourceConfig::Disconnected;
                                    regs.clear();
                                    prev_regs.clear();
                                    if let Some((w, _, path)) = rec_state.take() {
                                        let st = w.stats();
                                        drop(w);
                                        let kept_path = if st.frames == 0 {
                                            let _ = std::fs::remove_file(&path);
                                            None
                                        } else {
                                            Some(path)
                                        };
                                        let _ = ev_tx.send(PollerEvent::RecStatus {
                                            active: false,
                                            frames: st.frames,
                                            duration_ms: st.duration_ms,
                                            range_label: String::new(),
                                            path: kept_path,
                                        });
                                    }
                                    let _ = ev_tx.send(PollerEvent::ConnState(
                                        ConnState::Disconnected,
                                        "已断开 PLC 连接".into(),
                                    ));
                                }
                                PollerCmd::SetTable(t) => {
                                    table = t;
                                    view_idx = 0;
                                    regs.clear();
                                    prev_regs.clear();
                                    tick = 0;
                                    let _ = ev_tx.send(PollerEvent::Status(format!(
                                        "点表已加载: {} ({} 个有效点位，{} 个视图)",
                                        table.source_name,
                                        table.effective_rows.len(),
                                        table.views.len()
                                    )));
                                }
                                PollerCmd::UpdateTable(t) => {
                                    // 仅切换启用/取消勾选：保留当前寄存器缓存与 tick，
                                    // 下一拍直接用新点表解码，历史曲线由 UI 侧重新解码保留。
                                    table = t;
                                }
                                PollerCmd::SetProbeAddrs(addrs) => {
                                    probe_addrs = addrs.into_iter().filter(|a| *a >= 40001).collect();
                                }
                                PollerCmd::SetRawScan(spec) => {
                                    raw_scan = spec.map(|(start, count)| {
                                        (
                                            start.max(RAW_SCAN_START),
                                            count.clamp(1, RAW_SCAN_MAX_COUNT),
                                        )
                                    });
                                }
                                PollerCmd::SetViewIdx(idx) => {
                                    view_idx = idx;
                                    if !regs.is_empty() && !table.is_empty() {
                                        let sample_ms = session_start.elapsed().as_millis() as u64;
                                        let ts = Local::now().format("%H:%M:%S%.3f").to_string();
                                        let frame = decode_frame_at(
                                            &table,
                                            view_idx,
                                            &regs,
                                            &prev_regs,
                                            tick,
                                            sample_ms,
                                            ts,
                                        );
                                        let _ = ev_tx.send(PollerEvent::Frame(frame));
                                    }
                                }
                                PollerCmd::SetPaused(p) => paused = p,
                                PollerCmd::SetAllowLiveWrite(allow) => allow_live_write = allow,
                                PollerCmd::ManualFlipBit { addr, bit } => {
                                    let next_val = regs.get(&addr).copied().unwrap_or(0) ^ (1 << bit);
                                    handle_fc06_write(
                                        allow_live_write,
                                        &mut live_ctx,
                                        &ev_tx,
                                        addr,
                                        next_val,
                                    )
                                    .await;
                                }
                                PollerCmd::ManualWriteWord { addr, val } => {
                                    handle_fc06_write(
                                        allow_live_write,
                                        &mut live_ctx,
                                        &ev_tx,
                                        addr,
                                        val,
                                    )
                                    .await;
                                }
                                PollerCmd::StartRecording { path, header } => {
                                    // 防盲录：无点表且未开启原始扫描时，自动开启默认 40001..=40031 扫描段
                                    if table.is_empty() && raw_scan.is_none() {
                                        raw_scan = Some((RAW_SCAN_START, RAW_SCAN_DEFAULT_COUNT));
                                    }
                                    match RecWriter::create(&path, &header) {
                                        Ok(writer) => {
                                            rec_force_keyframe = true;
                                            let init_range = if !table.is_empty() {
                                                let addrs = table.all_addresses();
                                                format!("除尘器配置 ({}词)", addrs.len())
                                            } else if !regs.is_empty() {
                                                format_reg_range_label(&regs)
                                            } else if let Some((s, c)) = raw_scan {
                                                format!("{}..={} ({}词)", s, s + c.saturating_sub(1), c)
                                            } else {
                                                "等待首帧".to_string()
                                            };
                                            rec_state = Some((writer, Instant::now(), path.clone()));
                                            let _ = ev_tx.send(PollerEvent::RecStatus {
                                                active: true,
                                                frames: 0,
                                                duration_ms: 0,
                                                range_label: init_range,
                                                path: Some(path.clone()),
                                            });
                                            let _ = ev_tx.send(PollerEvent::Status(format!(
                                                "开始录制: {}",
                                                path.display()
                                            )));
                                        }
                                        Err(err) => {
                                            let _ = ev_tx.send(PollerEvent::Error(format!(
                                                "启动录制失败: {}",
                                                err
                                            )));
                                        }
                                    }
                                }
                                PollerCmd::StopRecording => {
                                    if let Some((writer, _, path)) = rec_state.take() {
                                        let st = writer.stats();
                                        drop(writer);
                                        let msg = if st.frames == 0 {
                                            let _ = std::fs::remove_file(&path);
                                            "录制已停止（期间未收到有效 PLC 采样帧，已自动清理空文件）".to_string()
                                        } else {
                                            format!(
                                                "录制已停止: {} ({} 帧, {:.1}s, {:.1} KB)",
                                                path.display(),
                                                st.frames,
                                                st.duration_ms as f64 / 1000.0,
                                                st.bytes as f64 / 1024.0
                                            )
                                        };
                                        let _ = ev_tx.send(PollerEvent::RecStatus {
                                            active: false,
                                            frames: st.frames,
                                            duration_ms: st.duration_ms,
                                            range_label: String::new(),
                                            path: (st.frames > 0).then_some(path),
                                        });
                                        let _ = ev_tx.send(PollerEvent::Status(msg));
                                    }
                                }
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(poll_ms)) => {
                            if paused || !source.is_connected_target() {
                                continue;
                            }

                            // 先连接设备：没有点表时也建立连接并保持连接状态，
                            // 只是不读取寄存器、不产生数据帧，等待用户导入点表或应用手动配置。
                            // 配置引导打开时即使无点表也会按临时探测地址读取并输出探测帧。
                            let has_table = !table.is_empty();
                            let has_probe = !probe_addrs.is_empty();
                            let has_raw_scan = raw_scan.is_some();
                            let has_any_read = has_table || has_probe || has_raw_scan;

                            match &source {
                                SourceConfig::Disconnected => continue,
                                SourceConfig::ModbusTcp {
                                    host,
                                    port,
                                    slave_id,
                                    timeout_ms,
                                    ..
                                } => {
                                    if live_ctx.is_none() {
                                        match connect_tcp(host, *port, *slave_id, *timeout_ms).await {
                                            Ok(ctx) => {
                                                live_ctx = Some(ctx);
                                                if rec_state.is_some() {
                                                    rec_force_keyframe = true;
                                                }
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Connected,
                                                    if has_table {
                                                        format!("已连接 TCP {}:{} [ID={}]", host, port, slave_id)
                                                    } else {
                                                        format!(
                                                            "已连接 TCP {}:{} [ID={}] · 尚未导入点表，也未配置公共点位",
                                                            host, port, slave_id
                                                        )
                                                    },
                                                ));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Error,
                                                    format!("TCP 连接失败: {}", err),
                                                ));
                                                continue;
                                            }
                                        }
                                    }
                                    if !has_any_read {
                                        continue;
                                    }
                                    if let Some(ctx) = live_ctx.as_mut() {
                                        match poll_ranges(ctx, &table, &probe_addrs, raw_scan, *timeout_ms).await {
                                            Ok(map) => {
                                                tick += 1;
                                                prev_regs = regs.clone();
                                                regs = map;
                                                let sample_ms = session_start.elapsed().as_millis() as u64;
                                                let ts = Local::now().format("%H:%M:%S%.3f").to_string();
                                                record_polled_regs(
                                                    &mut rec_state,
                                                    &mut rec_force_keyframe,
                                                    &table,
                                                    &regs,
                                                    &ev_tx,
                                                );
                                                let frame = if has_table {
                                                    decode_frame_at(&table, view_idx, &regs, &prev_regs, tick, sample_ms, ts)
                                                } else {
                                                    probe_frame_at(&regs, &prev_regs, tick, sample_ms, ts)
                                                };
                                                let _ = ev_tx.send(PollerEvent::Frame(frame));
                                            }
                                            Err(err) => {
                                                live_ctx = None;
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Error,
                                                    format!("TCP FC03 读取失败，等待重连: {}", err),
                                                ));
                                            }
                                        }
                                    }
                                }
                                SourceConfig::ModbusRtu {
                                    port_name,
                                    baud_rate,
                                    data_bits,
                                    parity,
                                    stop_bits,
                                    slave_id,
                                    timeout_ms,
                                    ..
                                } => {
                                    if live_ctx.is_none() {
                                        match connect_rtu(
                                            port_name,
                                            *baud_rate,
                                            *data_bits,
                                            *parity,
                                            *stop_bits,
                                            *slave_id,
                                        ) {
                                            Ok(ctx) => {
                                                live_ctx = Some(ctx);
                                                if rec_state.is_some() {
                                                    rec_force_keyframe = true;
                                                }
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Connected,
                                                    if has_table {
                                                        format!("已打开串口 {} @{} [ID={}]", port_name, baud_rate, slave_id)
                                                    } else {
                                                        format!(
                                                            "已打开串口 {} @{} [ID={}] · 尚未导入点表，也未配置公共点位",
                                                            port_name, baud_rate, slave_id
                                                        )
                                                    },
                                                ));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Error,
                                                    format!("串口打开失败: {}", err),
                                                ));
                                                continue;
                                            }
                                        }
                                    }
                                    if !has_any_read {
                                        continue;
                                    }
                                    if let Some(ctx) = live_ctx.as_mut() {
                                        match poll_ranges(ctx, &table, &probe_addrs, raw_scan, *timeout_ms).await {
                                            Ok(map) => {
                                                tick += 1;
                                                prev_regs = regs.clone();
                                                regs = map;
                                                let sample_ms = session_start.elapsed().as_millis() as u64;
                                                let ts = Local::now().format("%H:%M:%S%.3f").to_string();
                                                record_polled_regs(
                                                    &mut rec_state,
                                                    &mut rec_force_keyframe,
                                                    &table,
                                                    &regs,
                                                    &ev_tx,
                                                );
                                                let frame = if has_table {
                                                    decode_frame_at(&table, view_idx, &regs, &prev_regs, tick, sample_ms, ts)
                                                } else {
                                                    probe_frame_at(&regs, &prev_regs, tick, sample_ms, ts)
                                                };
                                                let _ = ev_tx.send(PollerEvent::Frame(frame));
                                            }
                                            Err(err) => {
                                                live_ctx = None;
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Error,
                                                    format!("RTU FC03 读取失败，等待重试: {}", err),
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        })
        .expect("failed to spawn poller thread");

    (cmd_tx, ev_rx)
}

fn record_polled_regs(
    rec_state: &mut Option<(RecWriter, Instant, PathBuf)>,
    rec_force_keyframe: &mut bool,
    table: &BmsPointTable,
    regs: &RegisterMap,
    ev_tx: &mpsc::UnboundedSender<PollerEvent>,
) {
    let Some((writer, rec_start, path)) = rec_state.as_mut() else {
        return;
    };
    // 已应用除尘器点表时，严格只录制点表配置的寄存器，不再把原始寄存器抽屉默认的 40001..=40031 混入录制文件
    let filtered: RegisterMap;
    let rec_regs: &RegisterMap = if !table.is_empty() {
        let allowed = table.all_addresses();
        filtered = regs
            .iter()
            .filter(|(addr, _)| allowed.contains(addr))
            .map(|(&a, &v)| (a, v))
            .collect();
        &filtered
    } else {
        regs
    };
    let t_ms = rec_start.elapsed().as_millis() as u64;
    match writer.write_frame(t_ms, rec_regs, *rec_force_keyframe) {
        Ok(()) => {
            *rec_force_keyframe = false;
            let st = writer.stats();
            if st.frames == 1 || st.frames % 5 == 0 {
                let label = if !table.is_empty() {
                    format!("除尘器配置 ({}词)", rec_regs.len())
                } else {
                    format_reg_range_label(rec_regs)
                };
                let _ = ev_tx.send(PollerEvent::RecStatus {
                    active: true,
                    frames: st.frames,
                    duration_ms: st.duration_ms,
                    range_label: label,
                    path: Some(path.clone()),
                });
            }
        }
        Err(err) => {
            let p = path.clone();
            *rec_state = None;
            let _ = ev_tx.send(PollerEvent::RecStatus {
                active: false,
                frames: 0,
                duration_ms: 0,
                range_label: String::new(),
                path: Some(p),
            });
            let _ = ev_tx.send(PollerEvent::Error(format!("录制写入失败，已自动停止: {}", err)));
        }
    }
}

async fn handle_fc06_write(
    allow_live_write: bool,
    live_ctx: &mut Option<tokio_modbus::client::Context>,
    ev_tx: &mpsc::UnboundedSender<PollerEvent>,
    addr: u16,
    next_val: u16,
) {
    if !allow_live_write {
        let _ = ev_tx.send(PollerEvent::Error(
            "联机 PLC 默认只读，如需写入请先解锁「允许 FC06 调试写入」".into(),
        ));
        return;
    }
    let Some(ctx) = live_ctx.as_mut() else {
        let _ = ev_tx.send(PollerEvent::Error("尚未连接 PLC，无法执行 FC06 写入".into()));
        return;
    };
    let pdu = addr.saturating_sub(40001);
    match ctx.write_single_register(pdu, next_val).await {
        Ok(Ok(())) => {
            let _ = ev_tx.send(PollerEvent::Status(format!(
                "FC06 已写入 {} = {} (0x{:04X})",
                addr, next_val, next_val
            )));
        }
        Ok(Err(exc)) => {
            let _ = ev_tx.send(PollerEvent::Error(format!("FC06 异常码: {:?}", exc)));
        }
        Err(err) => {
            let _ = ev_tx.send(PollerEvent::Error(format!("FC06 写入失败: {}", err)));
        }
    }
}

async fn connect_tcp(
    host: &str,
    port: u16,
    slave_id: u8,
    timeout_ms: u64,
) -> Result<tokio_modbus::client::Context> {
    let addr: SocketAddr = format!("{}:{}", host.trim(), port)
        .parse()
        .with_context(|| format!("无效 TCP 地址: {}:{}", host, port))?;
    let ctx = tokio::time::timeout(
        Duration::from_millis(timeout_ms.max(200)),
        tcp::connect_slave(addr, Slave(slave_id)),
    )
    .await
    .context("TCP 连接超时")?
    .context("Modbus TCP 握手失败")?;
    Ok(ctx)
}

fn connect_rtu(
    port_name: &str,
    baud_rate: u32,
    data_bits: SerialDataBits,
    parity: SerialParity,
    stop_bits: SerialStopBits,
    slave_id: u8,
) -> Result<tokio_modbus::client::Context> {
    let db = match data_bits {
        SerialDataBits::Seven => DataBits::Seven,
        SerialDataBits::Eight => DataBits::Eight,
    };
    let pa = match parity {
        SerialParity::None => Parity::None,
        SerialParity::Even => Parity::Even,
        SerialParity::Odd => Parity::Odd,
    };
    let sb = match stop_bits {
        SerialStopBits::One => StopBits::One,
        SerialStopBits::Two => StopBits::Two,
    };
    let builder = tokio_serial::new(port_name.trim(), baud_rate)
        .data_bits(db)
        .parity(pa)
        .stop_bits(sb);
    let serial = tokio_serial::SerialStream::open(&builder)
        .with_context(|| format!("无法打开串口 {}", port_name))?;
    Ok(rtu::attach_slave(serial, Slave(slave_id)))
}

async fn poll_ranges(
    ctx: &mut tokio_modbus::client::Context,
    table: &BmsPointTable,
    probe_addrs: &BTreeSet<u16>,
    raw_scan: Option<(u16, u16)>,
    timeout_ms: u64,
) -> Result<RegisterMap> {
    let table_addrs = table.all_addresses();
    let mut map = RegisterMap::new();
    // 1) 已应用点表的地址：读取失败视为通讯异常（触发重连）
    for r in crate::model::coalesce_addr_set(table_addrs.clone(), 8, 120) {
        let words = tokio::time::timeout(
            Duration::from_millis(timeout_ms.max(200)),
            ctx.read_holding_registers(r.pdu_offset(), r.count),
        )
        .await
        .context("FC03 应答超时")?
        .context("Modbus 传输错误")?
        .map_err(|exc| anyhow::anyhow!("Modbus 异常码: {:?}", exc))?;
        for (i, w) in words.into_iter().enumerate() {
            map.insert(r.start_addr + i as u16, w);
        }
    }
    // 2) 配置引导临时探测地址 + 原始寄存器抽屉连续段：仅读尚未覆盖的地址，单段失败不影响主轮询
    let mut extra: BTreeSet<u16> = probe_addrs
        .iter()
        .copied()
        .filter(|a| *a >= 40001 && !table_addrs.contains(a))
        .collect();
    if let Some((start, count)) = raw_scan {
        let s = start.max(RAW_SCAN_START);
        let c = count.clamp(1, RAW_SCAN_MAX_COUNT);
        for offset in 0..c {
            if let Some(addr) = s.checked_add(offset) {
                if !table_addrs.contains(&addr) {
                    extra.insert(addr);
                }
            }
        }
    }
    for r in crate::model::coalesce_addr_set(extra, 8, 120) {
        let res = tokio::time::timeout(
            Duration::from_millis(timeout_ms.max(200)),
            ctx.read_holding_registers(r.pdu_offset(), r.count),
        )
        .await;
        if let Ok(Ok(Ok(words))) = res {
            for (i, w) in words.into_iter().enumerate() {
                map.insert(r.start_addr + i as u16, w);
            }
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use crate::wizard::{PoppetActionKind, WizardProfile};

    /// 极简 Modbus TCP 从站：只应答 FC03（保持寄存器读），返回固定寄存器表。
    fn spawn_mock_modbus_slave(regs: Vec<u16>) -> (u16, Arc<AtomicBool>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                let mut buf = [0u8; 260];
                while let Ok(n) = stream.read(&mut buf) {
                    if n < 12 {
                        break;
                    }
                    let trans = [buf[0], buf[1]];
                    let proto = [buf[2], buf[3]];
                    let unit = buf[6];
                    let func = buf[7];
                    if func != 3 {
                        break;
                    }
                    let start = u16::from_be_bytes([buf[8], buf[9]]);
                    let qty = u16::from_be_bytes([buf[10], buf[11]]) as usize;
                    let mut pdu = vec![0x03u8, (qty * 2) as u8];
                    for i in 0..qty {
                        let v = regs
                            .get(start as usize + i)
                            .copied()
                            .unwrap_or(0);
                        pdu.extend_from_slice(&v.to_be_bytes());
                    }
                    let mut frame = Vec::with_capacity(7 + pdu.len());
                    frame.extend_from_slice(&trans);
                    frame.extend_from_slice(&proto);
                    frame.extend_from_slice(&((pdu.len() + 1) as u16).to_be_bytes());
                    frame.push(unit);
                    frame.extend_from_slice(&pdu);
                    if stream.write_all(&frame).is_err() {
                        break;
                    }
                }
            }
        });
        (port, stop)
    }

    fn sample_table() -> BmsPointTable {
        let mut profile = WizardProfile::default_single();
        let lane = &mut profile.lanes[0];
        lane.chamber_count = "12".into();
        lane.valve_count = "13".into();
        lane.poppet_action_kind = PoppetActionKind::DualBit;
        lane.poppet_on_addr = "40020:0".into();
        lane.poppet_off_addr = "40024:0".into();
        lane.pulse_addr = "40028:0".into();
        profile.to_point_table(None).unwrap().0
    }

    #[test]
    fn test_connect_first_without_table_then_apply_table_later() {
        // PDU 下标 = addr - 40001；40020:0=1(1#得电)、40024:0=0(1#失电)、40028:2=1(3#脉冲阀)
        let mut regs = vec![0u16; 40];
        regs[19] = 0b1;
        regs[23] = 0b1111_1111_1111_1110;
        regs[27] = 0b100;
        let (port, stop) = spawn_mock_modbus_slave(regs);

        let (cmd_tx, mut ev_rx) = spawn_poller(BmsPointTable::default());
        let _ = cmd_tx.send(PollerCmd::Connect(SourceConfig::ModbusTcp {
            host: "127.0.0.1".into(),
            port,
            slave_id: 1,
            poll_ms: 60,
            timeout_ms: 600,
        }));

        // 1) 未导入/未配置点表时也必须先连上，且不产生任何数据帧。
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut saw_connected = false;
        let mut frames_before_table = 0usize;
        while std::time::Instant::now() < deadline && !saw_connected {
            match ev_rx.try_recv() {
                Ok(PollerEvent::ConnState(st, _)) => {
                    if st == ConnState::Connected {
                        saw_connected = true;
                    }
                }
                Ok(PollerEvent::Frame(_)) => frames_before_table += 1,
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert!(saw_connected, "未导入点表也必须能够建立并保持连接");

        let settle = std::time::Instant::now() + Duration::from_millis(300);
        while std::time::Instant::now() < settle {
            if let Ok(PollerEvent::Frame(_)) = ev_rx.try_recv() {
                frames_before_table += 1;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            frames_before_table, 0,
            "没有任何已应用的点表时不得凭空产生探测数据帧"
        );

        // 2) 此时再应用向导/导入点表，立即开始按点表解码出帧。
        let _ = cmd_tx.send(PollerCmd::SetTable(sample_table()));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut frame = None;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) => {
                    frame = Some(f);
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }

        let _ = cmd_tx.send(PollerCmd::Disconnect);
        stop.store(true, Ordering::Relaxed);

        let frame = frame.expect("应用点表后应开始输出实时帧");
        assert_eq!(frame.groups.len(), 1);
        let g = &frame.groups[0];
        assert_eq!(g.chambers.len(), 12);
        assert_eq!(g.active_ch_num, 1);
        assert_eq!(g.active_pulse_val, 3);
    }

    #[test]
    fn test_probe_addrs_read_without_table_and_merge_with_table() {
        // 寄存器表：40001=11, 40009=22, 40015=33, 40020=0b101
        let mut regs = vec![0u16; 40];
        regs[0] = 11;
        regs[8] = 22;
        regs[14] = 33;
        regs[19] = 0b101;
        let (port, stop) = spawn_mock_modbus_slave(regs);

        let (cmd_tx, mut ev_rx) = spawn_poller(BmsPointTable::default());
        let _ = cmd_tx.send(PollerCmd::Connect(SourceConfig::ModbusTcp {
            host: "127.0.0.1".into(),
            port,
            slave_id: 1,
            poll_ms: 60,
            timeout_ms: 600,
        }));

        // 1) 尚未应用点表，仅下发向导临时探测地址：应输出只含寄存器快照的探测帧
        let _ = cmd_tx.send(PollerCmd::SetProbeAddrs(vec![40001, 40009, 40015]));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut probe = None;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) if f.groups.is_empty() && f.analogs.is_empty() => {
                    if f.registers.get(&40001) == Some(&11) {
                        probe = Some(f);
                        break;
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let probe = probe.expect("无点表时向导探测地址应能读到实时寄存器");
        assert_eq!(probe.registers.get(&40001), Some(&11));
        assert_eq!(probe.registers.get(&40009), Some(&22));
        assert_eq!(probe.registers.get(&40015), Some(&33));
        assert!(probe.reg_descs.is_empty());

        // 2) 应用旧点表（只含 40020）后，探测地址 40001 仍应被合并读取
        let _ = cmd_tx.send(PollerCmd::SetTable(sample_table()));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut merged = None;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) if !f.groups.is_empty() => {
                    if f.registers.get(&40001) == Some(&11) {
                        merged = Some(f);
                        break;
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let merged = merged.expect("已有旧点表时，向导新填地址也应合并读取");
        assert_eq!(merged.registers.get(&40001), Some(&11));
        assert_eq!(merged.registers.get(&40020), Some(&0b101));

        // 3) 清空探测地址后不再读取 40001
        let _ = cmd_tx.send(PollerCmd::SetProbeAddrs(Vec::new()));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut cleared = false;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) if !f.groups.is_empty() => {
                    if !f.registers.contains_key(&40001) {
                        cleared = true;
                        break;
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert!(cleared, "关闭向导后应停止读取临时探测地址");

        let _ = cmd_tx.send(PollerCmd::Disconnect);
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn test_raw_scan_reads_default_31_and_max_301_across_fc03_chunks() {
        // 构造 310 个寄存器：40001=101, 40031=131, 40301=401
        let mut regs = vec![0u16; 310];
        regs[0] = 101;
        regs[30] = 131;
        regs[300] = 401;
        let (port, stop) = spawn_mock_modbus_slave(regs);

        let (cmd_tx, mut ev_rx) = spawn_poller(BmsPointTable::default());
        let _ = cmd_tx.send(PollerCmd::SetRawScan(Some((
            RAW_SCAN_START,
            RAW_SCAN_DEFAULT_COUNT,
        ))));
        let _ = cmd_tx.send(PollerCmd::Connect(SourceConfig::ModbusTcp {
            host: "127.0.0.1".into(),
            port,
            slave_id: 1,
            poll_ms: 60,
            timeout_ms: 600,
        }));

        // 1) 默认 40001..=40031
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut f1 = None;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) if f.registers.get(&40001) == Some(&101) => {
                    f1 = Some(f);
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let f1 = f1.expect("开启原始寄存器扫描后应读到 40001..=40031");
        assert_eq!(f1.registers.get(&40001), Some(&101));
        assert_eq!(f1.registers.get(&40031), Some(&131));
        assert!(!f1.registers.contains_key(&40301));

        // 2) 切到最大 40001..=40301（301 个寄存器，自动按 <=120 词分段读取）
        let _ = cmd_tx.send(PollerCmd::SetRawScan(Some((
            RAW_SCAN_START,
            RAW_SCAN_MAX_COUNT,
        ))));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut f2 = None;
        while std::time::Instant::now() < deadline {
            match ev_rx.try_recv() {
                Ok(PollerEvent::Frame(f)) if f.registers.get(&40301) == Some(&401) => {
                    f2 = Some(f);
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let f2 = f2.expect("切到 40001..=40301 后应分段读到 40301");
        assert_eq!(f2.registers.get(&40001), Some(&101));
        assert_eq!(f2.registers.get(&40301), Some(&401));

        let _ = cmd_tx.send(PollerCmd::Disconnect);
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn test_recording_without_point_table_auto_enables_raw_scan() {
        let mut regs = vec![0u16; 40];
        regs[0] = 321; // 40001
        regs[30] = 654; // 40031
        let (port, stop) = spawn_mock_modbus_slave(regs);
        let (cmd_tx, mut ev_rx) = spawn_poller(BmsPointTable::default());

        let rec_path = std::env::temp_dir().join(format!(
            "pulsescope_poller_rec_{}.psrec",
            std::process::id()
        ));
        let header = crate::recorder::RecHeader {
            v: crate::recorder::REC_VERSION,
            started_at: chrono::Local::now().to_rfc3339(),
            source: format!("TCP 127.0.0.1:{} [ID=1] 60ms", port),
            poll_ms: 60,
            mismatch_timeout_ms: 3000,
            baghouse_name: String::new(),
            event_name: String::new(),
            table: None,
        };

        let _ = cmd_tx.send(PollerCmd::Connect(SourceConfig::ModbusTcp {
            host: "127.0.0.1".into(),
            port,
            slave_id: 1,
            poll_ms: 60,
            timeout_ms: 800,
        }));
        let _ = cmd_tx.send(PollerCmd::StartRecording {
            path: rec_path.clone(),
            header,
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut recorded = false;
        while std::time::Instant::now() < deadline {
            if let Ok(PollerEvent::RecStatus { active: true, frames, .. }) = ev_rx.try_recv() {
                if frames >= 1 {
                    recorded = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = cmd_tx.send(PollerCmd::StopRecording);
        let _ = cmd_tx.send(PollerCmd::Disconnect);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(recorded, "无点表启动录制应自动开启原始扫描并录到有效帧");

        let session = crate::recorder::RecSession::load(&rec_path).expect("录制的 .psrec 应可正常加载");
        assert!(!session.is_empty());
        let r0 = session.regs_at(0);
        assert_eq!(r0.get(&40001), Some(&321));
        assert_eq!(r0.get(&40031), Some(&654));
        let _ = std::fs::remove_file(&rec_path);
    }

    #[test]
    fn test_recording_with_point_table_excludes_default_raw_scan() {
        let mut regs = vec![0u16; 40];
        regs[0] = 111; // 40001 (raw_scan only, NOT in table)
        regs[19] = 222; // 40020 (in table)
        let (port, stop) = spawn_mock_modbus_slave(regs);

        let rows = vec![vec!["1#箱提升阀得电".into(), "Bool".into(), "40020:0".into(), "".into()]];
        let table = crate::excel::parse_bms_matrix(&rows, "test.xlsx".into()).unwrap();
        let (cmd_tx, mut ev_rx) = spawn_poller(table.clone());
        // 即使同时开启原始寄存器抽屉扫描 40001..=40031，录制也不应混入 40001
        let _ = cmd_tx.send(PollerCmd::SetRawScan(Some((RAW_SCAN_START, RAW_SCAN_DEFAULT_COUNT))));

        let rec_path = std::env::temp_dir().join(format!(
            "pulsescope_poller_rec_tbl_{}.psrec",
            std::process::id()
        ));
        let header = crate::recorder::RecHeader {
            v: crate::recorder::REC_VERSION,
            started_at: chrono::Local::now().to_rfc3339(),
            source: format!("TCP 127.0.0.1:{} [ID=1] 60ms", port),
            poll_ms: 60,
            mismatch_timeout_ms: 3000,
            baghouse_name: "测试除尘器".into(),
            event_name: String::new(),
            table: Some(table),
        };
        let _ = cmd_tx.send(PollerCmd::Connect(SourceConfig::ModbusTcp {
            host: "127.0.0.1".into(),
            port,
            slave_id: 1,
            poll_ms: 60,
            timeout_ms: 800,
        }));
        let _ = cmd_tx.send(PollerCmd::StartRecording {
            path: rec_path.clone(),
            header,
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut recorded = false;
        while std::time::Instant::now() < deadline {
            if let Ok(PollerEvent::RecStatus { active: true, frames, .. }) = ev_rx.try_recv() {
                if frames >= 1 {
                    recorded = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = cmd_tx.send(PollerCmd::StopRecording);
        let _ = cmd_tx.send(PollerCmd::Disconnect);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(recorded);

        let session = crate::recorder::RecSession::load(&rec_path).unwrap();
        let r0 = session.regs_at(0);
        assert_eq!(r0.get(&40020), Some(&222));
        assert_eq!(r0.get(&40001), None, "已配点表时录制不应混入抽屉默认 40001");
        let _ = std::fs::remove_file(&rec_path);
    }
}
