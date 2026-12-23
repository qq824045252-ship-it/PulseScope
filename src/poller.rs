use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio_modbus::prelude::*;
use tokio_serial::{DataBits, Parity, StopBits};

use crate::decoder::decode_frame;
use crate::model::{
    BmsPointTable, ConnState, DecodedFrame, RegisterMap, SerialDataBits, SerialParity,
    SerialStopBits, SourceConfig,
};

#[derive(Debug)]
pub enum PollerCmd {
    Connect(SourceConfig),
    Disconnect,
    SetTable(BmsPointTable),
    SetViewIdx(usize),
    SetPaused(bool),
    SetAllowLiveWrite(bool),
    ManualFlipBit { addr: u16, bit: u8 },
    ManualWriteWord { addr: u16, val: u16 },
}

#[derive(Debug, Clone)]
pub enum PollerEvent {
    Frame(DecodedFrame),
    ConnState(ConnState, String),
    Status(String),
    Error(String),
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
                                    let _ = ev_tx.send(PollerEvent::ConnState(
                                        ConnState::Disconnected,
                                        "已断开 PLC 连接".into(),
                                    ));
                                }
                                PollerCmd::SetTable(t) => {
                                    table = t;
                                    view_idx = 0;
                                    let _ = ev_tx.send(PollerEvent::Status(format!(
                                        "点表已加载: {} ({} 个有效点位，{} 个视图)",
                                        table.source_name,
                                        table.effective_rows.len(),
                                        table.views.len()
                                    )));
                                }
                                PollerCmd::SetViewIdx(idx) => {
                                    view_idx = idx;
                                    if !regs.is_empty() && !table.is_empty() {
                                        let frame = decode_frame(&table, view_idx, &regs, &prev_regs, tick);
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
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_millis(poll_ms)) => {
                            if paused || !source.is_connected_target() {
                                continue;
                            }
                            if table.is_empty() {
                                let _ = ev_tx.send(PollerEvent::Error("尚未加载点表，请先导入 Excel 点位表".into()));
                                live_ctx = None;
                                source = SourceConfig::Disconnected;
                                let _ = ev_tx.send(PollerEvent::ConnState(
                                    ConnState::Disconnected,
                                    "请先导入点表再连接 PLC".into(),
                                ));
                                continue;
                            }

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
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Connected,
                                                    format!("已连接 TCP {}:{} [ID={}]", host, port, slave_id),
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
                                    if let Some(ctx) = live_ctx.as_mut() {
                                        match poll_ranges(ctx, &table, *timeout_ms).await {
                                            Ok(map) => {
                                                tick += 1;
                                                prev_regs = regs.clone();
                                                regs = map;
                                                let frame = decode_frame(&table, view_idx, &regs, &prev_regs, tick);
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
                                                let _ = ev_tx.send(PollerEvent::ConnState(
                                                    ConnState::Connected,
                                                    format!("已打开串口 {} @{} [ID={}]", port_name, baud_rate, slave_id),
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
                                    if let Some(ctx) = live_ctx.as_mut() {
                                        match poll_ranges(ctx, &table, *timeout_ms).await {
                                            Ok(map) => {
                                                tick += 1;
                                                prev_regs = regs.clone();
                                                regs = map;
                                                let frame = decode_frame(&table, view_idx, &regs, &prev_regs, tick);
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
    timeout_ms: u64,
) -> Result<RegisterMap> {
    let ranges = table.coalesce_read_ranges(8, 120);
    let mut map = RegisterMap::new();
    for r in ranges {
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
    Ok(map)
}
