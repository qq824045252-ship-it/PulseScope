use std::io::{ErrorKind, Read, Write};
#[cfg(test)]
use std::net::SocketAddr;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::model::RegisterMap;

struct SharedSimState {
    regs: RwLock<RegisterMap>,
    stop: AtomicBool,
    clients: AtomicUsize,
    requests: AtomicU64,
    /// 客户端连入/断开时回调（用于唤醒 UI 重绘连接数，暂停回放时也能即时刷新）
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// 轻量级本地 Modbus TCP 模拟从站（纯标准库 TcpListener，零新增依赖）。
/// 用于将 `.psrec` 回放中的原始 Holding Register（40001+）实时暴露给外部待调设备。
pub struct ModbusSimHandle {
    bind_addr: String,
    #[cfg(test)]
    local_addr: SocketAddr,
    shared: Arc<SharedSimState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl ModbusSimHandle {
    #[cfg(test)]
    pub fn start(bind_addr: &str, initial_regs: RegisterMap) -> Result<Self> {
        Self::start_with_waker(bind_addr, initial_regs, None)
    }

    /// 启动模拟从站；可选 `waker` 在客户端连入/断开时回调，用于唤醒 UI 重绘连接数。
    pub fn start_with_waker(
        bind_addr: &str,
        initial_regs: RegisterMap,
        waker: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        let trimmed = bind_addr.trim();
        let listener = TcpListener::bind(trimmed)
            .with_context(|| format!("无法监听 Modbus TCP 模拟地址 {}", trimmed))?;
        #[cfg(test)]
        let local_addr = listener.local_addr()?;
        listener
            .set_nonblocking(true)
            .context("设置模拟监听器非阻塞失败")?;

        let shared = Arc::new(SharedSimState {
            regs: RwLock::new(initial_regs),
            stop: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
            requests: AtomicU64::new(0),
            waker,
        });

        let thread_shared = Arc::clone(&shared);
        let accept_thread = thread::Builder::new()
            .name("pulsescope-modbus-sim".to_string())
            .spawn(move || accept_loop(listener, thread_shared))
            .context("启动 Modbus TCP 模拟线程失败")?;

        Ok(Self {
            bind_addr: trimmed.to_string(),
            #[cfg(test)]
            local_addr,
            shared,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn update_regs(&self, regs: &RegisterMap) {
        if let Ok(mut guard) = self.shared.regs.write() {
            *guard = regs.clone();
        }
    }

    pub fn client_count(&self) -> usize {
        self.shared.clients.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn request_count(&self) -> u64 {
        self.shared.requests.load(Ordering::Relaxed)
    }

    pub fn bind_addr(&self) -> &str {
        &self.bind_addr
    }

    #[cfg(test)]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ModbusSimHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<SharedSimState>) {
    while !shared.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let client_shared = Arc::clone(&shared);
                let _ = thread::Builder::new()
                    .name("pulsescope-modbus-sim-client".to_string())
                    .spawn(move || handle_client(stream, client_shared));
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                if shared.stop.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

struct ClientGuard {
    shared: Arc<SharedSimState>,
}

impl ClientGuard {
    fn new(shared: Arc<SharedSimState>) -> Self {
        shared.clients.fetch_add(1, Ordering::Relaxed);
        if let Some(waker) = &shared.waker {
            waker();
        }
        Self { shared }
    }
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.shared.clients.fetch_sub(1, Ordering::Relaxed);
        if let Some(waker) = &self.shared.waker {
            waker();
        }
    }
}

fn handle_client(mut stream: TcpStream, shared: Arc<SharedSimState>) {
    let _guard = ClientGuard::new(Arc::clone(&shared));
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut mbap = [0u8; 7];
    while !shared.stop.load(Ordering::Relaxed) {
        match read_exact_or_timeout(&mut stream, &mut mbap, &shared.stop) {
            ReadOutcome::Ok => {}
            ReadOutcome::Timeout => continue,
            ReadOutcome::Closed => break,
        }

        let tx_id = u16::from_be_bytes([mbap[0], mbap[1]]);
        let proto_id = u16::from_be_bytes([mbap[2], mbap[3]]);
        let length = u16::from_be_bytes([mbap[4], mbap[5]]) as usize;
        let unit_id = mbap[6];

        if proto_id != 0 || !(2..=260).contains(&length) {
            break;
        }

        let pdu_len = length - 1;
        let mut pdu = vec![0u8; pdu_len];
        match read_exact_or_timeout(&mut stream, &mut pdu, &shared.stop) {
            ReadOutcome::Ok => {}
            ReadOutcome::Timeout | ReadOutcome::Closed => break,
        }

        let resp_pdu = process_pdu(&pdu, &shared);
        let resp_len = (resp_pdu.len() + 1) as u16;
        let mut frame = Vec::with_capacity(7 + resp_pdu.len());
        frame.extend_from_slice(&tx_id.to_be_bytes());
        frame.extend_from_slice(&0u16.to_be_bytes());
        frame.extend_from_slice(&resp_len.to_be_bytes());
        frame.push(unit_id);
        frame.extend_from_slice(&resp_pdu);

        if stream.write_all(&frame).is_err() {
            break;
        }
    }
}

enum ReadOutcome {
    Ok,
    Timeout,
    Closed,
}

fn read_exact_or_timeout(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> ReadOutcome {
    let mut read = 0usize;
    while read < buf.len() {
        if stop.load(Ordering::Relaxed) {
            return ReadOutcome::Closed;
        }
        match stream.read(&mut buf[read..]) {
            Ok(0) => return ReadOutcome::Closed,
            Ok(n) => read += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if read == 0 {
                    return ReadOutcome::Timeout;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return ReadOutcome::Closed,
        }
    }
    ReadOutcome::Ok
}

fn process_pdu(pdu: &[u8], shared: &SharedSimState) -> Vec<u8> {
    let Some(&fc) = pdu.first() else {
        return vec![0x80, 0x01];
    };
    match fc {
        // FC03: Read Holding Registers (同时兼容 FC04 以便部分外部采集仪直接读取)
        0x03 | 0x04 => {
            if pdu.len() < 5 {
                return vec![fc | 0x80, 0x03];
            }
            let start_zero = u16::from_be_bytes([pdu[1], pdu[2]]);
            let qty = u16::from_be_bytes([pdu[3], pdu[4]]);
            if qty == 0 || qty > 125 {
                return vec![fc | 0x80, 0x03];
            }
            shared.requests.fetch_add(1, Ordering::Relaxed);
            let mut resp = Vec::with_capacity(2 + (qty as usize) * 2);
            resp.push(fc);
            resp.push((qty * 2) as u8);
            if let Ok(guard) = shared.regs.read() {
                for offset in 0..qty {
                    let val = 40001u16
                        .checked_add(start_zero)
                        .and_then(|a| a.checked_add(offset))
                        .and_then(|addr| guard.get(&addr).copied())
                        .unwrap_or(0);
                    resp.extend_from_slice(&val.to_be_bytes());
                }
            } else {
                resp.resize(2 + (qty as usize) * 2, 0);
            }
            resp
        }
        // FC06: Write Single Register — 静默按协议原样回包，不改录像数据，防止外部设备报通讯故障
        0x06 => {
            if pdu.len() < 5 {
                return vec![fc | 0x80, 0x03];
            }
            pdu[..5].to_vec()
        }
        // FC16: Write Multiple Registers — 静默按协议回包（起始地址 + 数量），不改录像数据
        0x10 => {
            if pdu.len() < 6 {
                return vec![fc | 0x80, 0x03];
            }
            pdu[..5].to_vec()
        }
        _ => vec![fc | 0x80, 0x01],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_mbap(stream: &mut TcpStream, tx_id: u16, unit_id: u8, pdu: &[u8]) -> (u16, u8, Vec<u8>) {
        let len = (pdu.len() + 1) as u16;
        let mut req = Vec::with_capacity(7 + pdu.len());
        req.extend_from_slice(&tx_id.to_be_bytes());
        req.extend_from_slice(&0u16.to_be_bytes());
        req.extend_from_slice(&len.to_be_bytes());
        req.push(unit_id);
        req.extend_from_slice(pdu);
        stream.write_all(&req).unwrap();

        let mut hdr = [0u8; 7];
        stream.read_exact(&mut hdr).unwrap();
        let r_tx = u16::from_be_bytes([hdr[0], hdr[1]]);
        let r_len = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
        let r_uid = hdr[6];
        let mut r_pdu = vec![0u8; r_len - 1];
        stream.read_exact(&mut r_pdu).unwrap();
        (r_tx, r_uid, r_pdu)
    }

    #[test]
    fn test_modbus_sim_fc03_updates_fc06_silent_ack_and_exception() {
        let mut initial = RegisterMap::new();
        initial.insert(40001, 148);
        initial.insert(40002, 282);
        initial.insert(40009, 5);

        let mut sim = ModbusSimHandle::start("127.0.0.1:0", initial).unwrap();
        let addr = sim.local_addr();
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // FC03 读取 40001..=40003（起始地址 0，数量 3），任意站号 7 应原样回填
        let (tx, uid, pdu) = send_mbap(&mut client, 0x1234, 7, &[0x03, 0x00, 0x00, 0x00, 0x03]);
        assert_eq!(tx, 0x1234);
        assert_eq!(uid, 7);
        assert_eq!(pdu, vec![0x03, 6, 0x00, 148, 0x01, 26, 0x00, 0x00]);
        assert_eq!(sim.request_count(), 1);
        assert_eq!(sim.client_count(), 1);

        // 更新回放帧寄存器后再次读取，应立即反映新值
        let mut next = RegisterMap::new();
        next.insert(40001, 300);
        next.insert(40002, 400);
        sim.update_regs(&next);
        let (_, _, pdu2) = send_mbap(&mut client, 0x1235, 1, &[0x03, 0x00, 0x00, 0x00, 0x02]);
        assert_eq!(pdu2, vec![0x03, 4, 0x01, 44, 0x01, 144]);

        // FC06 写入静默应答且不修改回放快照
        let (_, _, wr_pdu) = send_mbap(&mut client, 0x1236, 1, &[0x06, 0x00, 0x00, 0x12, 0x34]);
        assert_eq!(wr_pdu, vec![0x06, 0x00, 0x00, 0x12, 0x34]);
        let (_, _, pdu3) = send_mbap(&mut client, 0x1237, 1, &[0x03, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(pdu3, vec![0x03, 2, 0x01, 44]);

        // 不支持的功能码返回异常码 0x01
        let (_, _, ex_pdu) = send_mbap(&mut client, 0x1238, 1, &[0x01, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(ex_pdu, vec![0x81, 0x01]);

        drop(client);
        sim.stop();
    }

    #[test]
    fn test_modbus_sim_waker_notifies_on_client_connect_and_disconnect() {
        use std::time::Instant;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            hits_c.fetch_add(1, Ordering::Relaxed);
        });
        let mut sim =
            ModbusSimHandle::start_with_waker("127.0.0.1:0", RegisterMap::new(), Some(waker))
                .unwrap();
        let addr = sim.local_addr();
        let client = TcpStream::connect(addr).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while hits.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(hits.load(Ordering::Relaxed) >= 1, "客户端连入应触发唤醒回调");

        drop(client);
        let before = hits.load(Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(2);
        while hits.load(Ordering::Relaxed) <= before && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            hits.load(Ordering::Relaxed) > before,
            "客户端断开应触发唤醒回调"
        );
        sim.stop();
    }
}
