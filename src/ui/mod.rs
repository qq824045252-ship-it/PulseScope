mod registers;
mod schematic;
mod waveform;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::base::StyledExt;
use gpui_kit::*;
use tokio::sync::mpsc;

use crate::ai_bridge::AiBridge;
use crate::decoder::preview_frame;
use crate::excel::{export_bms_template_xlsx, load_bms_excel};
use crate::history::HistoryRing;
use crate::model::{
    BmsPointTable, ConnState, LogFilter, SerialDataBits, SerialParity, SerialStopBits,
    SourceConfig,
};
use crate::poller::{PollerCmd, PollerEvent, list_serial_ports, spawn_poller};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Registers,
    Logs,
    PointTable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnProtocol {
    Tcp,
    Rtu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditField {
    TcpHost,
    TcpPort,
    RtuPort,
    SlaveId,
    PollMs,
    TimeoutMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtnStyle {
    Normal,
    Primary,
    Success,
    Danger,
    Ghost,
}

/// 统一的深色工业风按钮
pub fn dark_btn(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    style: BtnStyle,
) -> Stateful<Div> {
    let (bg, border, fg, hover_bg) = match style {
        BtnStyle::Normal => (rgb(0x1e293b), rgb(0x334155), rgb(0xe2e8f0), rgb(0x334155)),
        BtnStyle::Primary => (rgb(0x0284c7), rgb(0x38bdf8), rgb(0xf8fafc), rgb(0x0369a1)),
        BtnStyle::Success => (rgb(0x065f46), rgb(0x10b981), rgb(0xd1fae5), rgb(0x047857)),
        BtnStyle::Danger => (rgb(0x881337), rgb(0xf43f5e), rgb(0xfecdd3), rgb(0x9f1239)),
        BtnStyle::Ghost => (rgb(0x0f172a), rgb(0x1e293b), rgb(0x94a3b8), rgb(0x1e293b)),
    };

    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px_2p5()
        .py_1()
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_xs()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(label.into())
}

pub struct PulseScopeApp {
    pub focus_handle: FocusHandle,
    pub editing_field: Option<EditField>,
    pub table: BmsPointTable,
    pub view_idx: usize,
    pub source: SourceConfig,
    pub conn_state: ConnState,
    pub log_filter: LogFilter,
    pub paused: bool,
    pub allow_live_write: bool,
    pub wave_window: usize,
    pub wave_expanded: bool,
    pub folded_tracks: BTreeSet<String>,
    pub hover_sample: Option<usize>,
    pub wave_plot_x_w: Rc<Cell<(f32, f32, f32)>>,
    // 右侧浮动诊断抽屉（默认收起）+ 流水自动滚底句柄 + 居中连接浮层
    pub show_drawer: bool,
    pub right_tab: RightTab,
    pub log_scroll_handle: ScrollHandle,
    pub show_conn_modal: bool,
    // 面向 AI 的本地结构化状态桥接 (http://127.0.0.1:18088/snapshot)
    pub ai_bridge: AiBridge,
    // 连接配置草稿
    pub proto: ConnProtocol,
    pub tcp_host: String,
    pub tcp_port_str: String,
    pub rtu_port: String,
    pub rtu_baud: u32,
    pub rtu_data_bits: SerialDataBits,
    pub rtu_parity: SerialParity,
    pub rtu_stop_bits: SerialStopBits,
    pub slave_id_str: String,
    pub poll_ms_str: String,
    pub timeout_ms_str: String,
    pub serial_ports: Vec<String>,
    pub status_line: String,
    pub history: HistoryRing,
    pub cmd_tx: mpsc::UnboundedSender<PollerCmd>,
}

const WAVE_WINDOWS: [usize; 3] = [60, 120, 180];
const BAUD_RATES: [u32; 6] = [4800, 9600, 19200, 38400, 57600, 115200];

impl PulseScopeApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let table = BmsPointTable::default();
        let (cmd_tx, mut ev_rx) = spawn_poller(table.clone());
        let ai_bridge = AiBridge::start(18088);
        let serial_ports = list_serial_ports();
        let default_rtu = serial_ports
            .first()
            .cloned()
            .unwrap_or_else(|| "/dev/ttyUSB0".into());

        cx.spawn(async move |this, cx| {
            while let Some(ev) = ev_rx.recv().await {
                let ok = this.update(cx, |app, cx| {
                    match ev {
                        PollerEvent::Frame(frame) => {
                            app.conn_state = ConnState::Connected;
                            if app.history.push_frame(frame) {
                                app.log_scroll_handle.scroll_to_bottom();
                            }
                        }
                        PollerEvent::ConnState(st, msg) => {
                            app.conn_state = st;
                            app.status_line = msg.clone();
                            app.history.push_info(
                                chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                msg,
                            );
                            app.log_scroll_handle.scroll_to_bottom();
                        }
                        PollerEvent::Status(msg) => {
                            app.status_line = msg.clone();
                            app.history.push_info(
                                chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                msg,
                            );
                            app.log_scroll_handle.scroll_to_bottom();
                        }
                        PollerEvent::Error(err) => {
                            app.status_line = err.clone();
                            app.history.push_info(
                                chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                format!("! {}", err),
                            );
                        }
                    }
                    app.ai_bridge
                        .update(&app.source, app.conn_state, &app.table, &app.history);
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            focus_handle: cx.focus_handle(),
            editing_field: None,
            table,
            view_idx: 0,
            source: SourceConfig::Disconnected,
            conn_state: ConnState::Disconnected,
            log_filter: LogFilter::All,
            paused: false,
            allow_live_write: false,
            wave_window: 120,
            wave_expanded: false,
            folded_tracks: BTreeSet::new(),
            hover_sample: None,
            wave_plot_x_w: Rc::new(Cell::new((0.0, 900.0, 300.0))),
            show_drawer: false,
            right_tab: RightTab::Registers,
            log_scroll_handle: ScrollHandle::new(),
            show_conn_modal: false,
            ai_bridge,
            proto: ConnProtocol::Tcp,
            tcp_host: "127.0.0.1".into(),
            tcp_port_str: "5020".into(),
            rtu_port: default_rtu,
            rtu_baud: 9600,
            rtu_data_bits: SerialDataBits::Eight,
            rtu_parity: SerialParity::None,
            rtu_stop_bits: SerialStopBits::One,
            slave_id_str: "1".into(),
            poll_ms_str: "200".into(),
            timeout_ms_str: "1500".into(),
            serial_ports,
            status_line: "请先导入 Excel 点表，再点右上「连接配置」联机 · AI 状态接口 127.0.0.1:18088/snapshot".into(),
            history: HistoryRing::new(300, 160),
            cmd_tx,
        }
    }

    pub fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if ev.keystroke.key.as_str() == "escape" {
            if self.editing_field.is_some() {
                self.editing_field = None;
            } else if self.show_conn_modal {
                self.show_conn_modal = false;
            } else if self.show_drawer {
                self.show_drawer = false;
            }
            cx.notify();
            return;
        }
        let Some(field) = self.editing_field else {
            return;
        };
        if ev.keystroke.modifiers.control
            || ev.keystroke.modifiers.alt
            || ev.keystroke.modifiers.platform
        {
            return;
        }
        match ev.keystroke.key.as_str() {
            "enter" => {
                self.editing_field = None;
                cx.notify();
                return;
            }
            "tab" => {
                self.editing_field = Some(self.next_field(field));
                cx.notify();
                return;
            }
            "backspace" => {
                self.field_mut(field).pop();
                cx.notify();
                return;
            }
            _ => {}
        }
        if let Some(ch_str) = ev.keystroke.key_char.as_deref() {
            for c in ch_str.chars() {
                if !c.is_ascii() || c.is_ascii_control() {
                    continue;
                }
                let allowed = match field {
                    EditField::TcpHost => c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == ':',
                    EditField::RtuPort => {
                        c.is_ascii_alphanumeric() || c == '/' || c == '\\' || c == '-' || c == '_' || c == '.'
                    }
                    EditField::TcpPort
                    | EditField::SlaveId
                    | EditField::PollMs
                    | EditField::TimeoutMs => c.is_ascii_digit(),
                };
                if allowed {
                    let target = self.field_mut(field);
                    if target.len() < 48 {
                        target.push(c);
                    }
                }
            }
            cx.notify();
        }
    }

    fn next_field(&self, cur: EditField) -> EditField {
        match self.proto {
            ConnProtocol::Tcp => match cur {
                EditField::TcpHost => EditField::TcpPort,
                EditField::TcpPort => EditField::SlaveId,
                EditField::SlaveId => EditField::PollMs,
                EditField::PollMs => EditField::TimeoutMs,
                _ => EditField::TcpHost,
            },
            ConnProtocol::Rtu => match cur {
                EditField::RtuPort => EditField::SlaveId,
                EditField::SlaveId => EditField::PollMs,
                EditField::PollMs => EditField::TimeoutMs,
                _ => EditField::RtuPort,
            },
        }
    }

    fn field_mut(&mut self, field: EditField) -> &mut String {
        match field {
            EditField::TcpHost => &mut self.tcp_host,
            EditField::TcpPort => &mut self.tcp_port_str,
            EditField::RtuPort => &mut self.rtu_port,
            EditField::SlaveId => &mut self.slave_id_str,
            EditField::PollMs => &mut self.poll_ms_str,
            EditField::TimeoutMs => &mut self.timeout_ms_str,
        }
    }

    fn field_value(&self, field: EditField) -> &str {
        match field {
            EditField::TcpHost => &self.tcp_host,
            EditField::TcpPort => &self.tcp_port_str,
            EditField::RtuPort => &self.rtu_port,
            EditField::SlaveId => &self.slave_id_str,
            EditField::PollMs => &self.poll_ms_str,
            EditField::TimeoutMs => &self.timeout_ms_str,
        }
    }

    pub fn apply_table(&mut self, next_table: BmsPointTable, cx: &mut Context<Self>) {
        self.status_line = format!(
            "已加载 {} ({} 点 · {} 个候选分组，请在「点表」中勾选实际使用分组)",
            next_table.source_name,
            next_table.effective_rows.len(),
            next_table.group_options.len()
        );
        self.table = next_table.clone();
        self.view_idx = 0;
        self.history.clear_wave();
        self.hover_sample = None;
        self.ai_bridge
            .update(&self.source, self.conn_state, &self.table, &self.history);
        let _ = self.cmd_tx.send(PollerCmd::SetTable(next_table));
        cx.notify();
    }

    pub fn import_excel(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Excel 点位表", &["xlsx", "xls"])
            .pick_file()
        {
            match load_bms_excel(&path) {
                Ok(next_table) => self.apply_table(next_table, cx),
                Err(err) => {
                    self.status_line = format!("Excel 导入失败: {}", err);
                    cx.notify();
                }
            }
        }
    }

    pub fn export_excel(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("BMS_通讯地址表_模板.xlsx")
            .add_filter("Excel 工作簿", &["xlsx"])
            .save_file()
        {
            match export_bms_template_xlsx(&self.table, &path) {
                Ok(()) => self.status_line = format!("已导出模板: {}", path.display()),
                Err(err) => self.status_line = format!("导出失败: {}", err),
            }
            cx.notify();
        }
    }

    pub fn export_ai_snapshot(&mut self, cx: &mut Context<Self>) {
        self.ai_bridge
            .update(&self.source, self.conn_state, &self.table, &self.history);
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("pulsescope_snapshot.json")
            .add_filter("JSON 诊断快照", &["json"])
            .save_file()
        {
            match self.ai_bridge.export_to_file(&path) {
                Ok(()) => self.status_line = format!("已导出 AI 诊断快照: {}", path.display()),
                Err(err) => self.status_line = format!("快照导出失败: {}", err),
            }
            cx.notify();
        }
    }

    pub fn connect_now(&mut self, cx: &mut Context<Self>) {
        if self.table.is_empty() {
            self.status_line = "请先导入 Excel 点表，再连接 PLC".into();
            self.right_tab = RightTab::PointTable;
            cx.notify();
            return;
        }
        self.editing_field = None;
        self.show_conn_modal = false;
        let slave_id = self.slave_id_str.trim().parse::<u8>().unwrap_or(1).max(1);
        let poll_ms = self.poll_ms_str.trim().parse::<u64>().unwrap_or(200).max(50);
        let timeout_ms = self.timeout_ms_str.trim().parse::<u64>().unwrap_or(1500).max(200);

        let cfg = match self.proto {
            ConnProtocol::Tcp => {
                let port = self.tcp_port_str.trim().parse::<u16>().unwrap_or(502);
                SourceConfig::ModbusTcp {
                    host: self.tcp_host.trim().to_string(),
                    port,
                    slave_id,
                    poll_ms,
                    timeout_ms,
                }
            }
            ConnProtocol::Rtu => SourceConfig::ModbusRtu {
                port_name: self.rtu_port.trim().to_string(),
                baud_rate: self.rtu_baud,
                data_bits: self.rtu_data_bits,
                parity: self.rtu_parity,
                stop_bits: self.rtu_stop_bits,
                slave_id,
                poll_ms,
                timeout_ms,
            },
        };

        self.source = cfg.clone();
        self.conn_state = ConnState::Connecting;
        self.paused = false;
        let _ = self.cmd_tx.send(PollerCmd::Connect(cfg));
        cx.notify();
    }

    pub fn disconnect_now(&mut self, cx: &mut Context<Self>) {
        self.source = SourceConfig::Disconnected;
        self.conn_state = ConnState::Disconnected;
        self.show_conn_modal = false;
        let _ = self.cmd_tx.send(PollerCmd::Disconnect);
        cx.notify();
    }

    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        let _ = self.cmd_tx.send(PollerCmd::SetPaused(self.paused));
        cx.notify();
    }

    pub fn cycle_wave_window(&mut self, cx: &mut Context<Self>) {
        let cur = WAVE_WINDOWS
            .iter()
            .position(|&w| w == self.wave_window)
            .unwrap_or(1);
        self.wave_window = WAVE_WINDOWS[(cur + 1) % WAVE_WINDOWS.len()];
        self.hover_sample = None;
        cx.notify();
    }

    pub fn toggle_wave_expand(&mut self, cx: &mut Context<Self>) {
        self.wave_expanded = !self.wave_expanded;
        cx.notify();
    }

    pub fn toggle_group(&mut self, key: &str, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_groups.contains(key);
        self.table.set_group_enabled(key, enabled);
        self.history.clear_wave();
        self.hover_sample = None;
        self.ai_bridge
            .update(&self.source, self.conn_state, &self.table, &self.history);
        let _ = self.cmd_tx.send(PollerCmd::SetTable(self.table.clone()));
        cx.notify();
    }

    pub fn toggle_signal(&mut self, signal: &str, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_signals.contains(signal);
        self.table.set_signal_enabled(signal, enabled);
        self.history.clear_wave();
        self.hover_sample = None;
        self.ai_bridge
            .update(&self.source, self.conn_state, &self.table, &self.history);
        let _ = self.cmd_tx.send(PollerCmd::SetTable(self.table.clone()));
        cx.notify();
    }

    pub fn toggle_analog(&mut self, addr: u16, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_analogs.contains(&addr);
        self.table.set_analog_enabled(addr, enabled);
        self.history.clear_wave();
        self.hover_sample = None;
        self.ai_bridge
            .update(&self.source, self.conn_state, &self.table, &self.history);
        let _ = self.cmd_tx.send(PollerCmd::SetTable(self.table.clone()));
        cx.notify();
    }

    pub fn set_view_idx(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.view_idx = idx;
        self.history.clear_wave();
        self.hover_sample = None;
        let _ = self.cmd_tx.send(PollerCmd::SetViewIdx(idx));
        cx.notify();
    }

    pub fn cycle_log_filter(&mut self, cx: &mut Context<Self>) {
        self.log_filter = match self.log_filter {
            LogFilter::All => LogFilter::Poppet,
            LogFilter::Poppet => LogFilter::Anomaly,
            LogFilter::Anomaly => LogFilter::All,
        };
        cx.notify();
    }

    pub fn toggle_live_write(&mut self, cx: &mut Context<Self>) {
        self.allow_live_write = !self.allow_live_write;
        let _ = self.cmd_tx.send(PollerCmd::SetAllowLiveWrite(self.allow_live_write));
        cx.notify();
    }

    pub fn flip_bit(&mut self, addr: u16, bit: u8, cx: &mut Context<Self>) {
        let _ = self.cmd_tx.send(PollerCmd::ManualFlipBit { addr, bit });
        cx.notify();
    }

    pub fn adjust_word(&mut self, addr: u16, delta: i32, cx: &mut Context<Self>) {
        let cur = self
            .history
            .latest()
            .and_then(|f| f.registers.get(&addr).copied())
            .unwrap_or(0) as i32;
        let next = (cur + delta).clamp(0, 65535) as u16;
        let _ = self.cmd_tx.send(PollerCmd::ManualWriteWord { addr, val: next });
        cx.notify();
    }

    fn render_modal_input(
        &self,
        id: &'static str,
        label: &'static str,
        field: EditField,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.editing_field == Some(field);
        let val = self.field_value(field).to_string();
        let display = if active { format!("{}|", val) } else { val };

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(90.0))
                    .text_right()
                    .text_xs()
                    .text_color(rgb(0x94a3b8))
                    .child(label),
            )
            .child(
                div()
                    .id(id)
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(rgb(0x0b0f17))
                    .border_1()
                    .border_color(if active { rgb(0x38bdf8) } else { rgb(0x334155) })
                    .text_xs()
                    .text_color(rgb(0xf8fafc))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.editing_field = Some(field);
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(display),
            )
    }

    /// 居中通讯连接配置浮层
    fn render_conn_modal(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_active = self.source.is_connected_target();

        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(90.0))
                            .text_right()
                            .text_xs()
                            .text_color(rgb(0x94a3b8))
                            .child("通讯协议"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .gap_2()
                            .child(
                                dark_btn(
                                    "modal-proto-tcp",
                                    "Modbus TCP",
                                    if self.proto == ConnProtocol::Tcp {
                                        BtnStyle::Primary
                                    } else {
                                        BtnStyle::Normal
                                    },
                                )
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.proto = ConnProtocol::Tcp;
                                    this.editing_field = None;
                                    cx.notify();
                                })),
                            )
                            .child(
                                dark_btn(
                                    "modal-proto-rtu",
                                    "Modbus RTU (串口)",
                                    if self.proto == ConnProtocol::Rtu {
                                        BtnStyle::Primary
                                    } else {
                                        BtnStyle::Normal
                                    },
                                )
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.proto = ConnProtocol::Rtu;
                                    this.editing_field = None;
                                    this.serial_ports = list_serial_ports();
                                    cx.notify();
                                })),
                            ),
                    ),
            );

        if self.proto == ConnProtocol::Tcp {
            body = body
                .child(self.render_modal_input("m-tcp-host", "PLC IP", EditField::TcpHost, cx))
                .child(self.render_modal_input("m-tcp-port", "端口 Port", EditField::TcpPort, cx));
        } else {
            body = body
                .child(self.render_modal_input("m-rtu-port", "串口设备", EditField::RtuPort, cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(div().w(px(90.0)))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .flex_1()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    dark_btn("m-rtu-scan", "扫描串口", BtnStyle::Ghost).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.serial_ports = list_serial_ports();
                                            if let Some(p) = this.serial_ports.first() {
                                                this.rtu_port = p.clone();
                                            }
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .children(self.serial_ports.iter().enumerate().map(|(i, p)| {
                                    let p_c = p.clone();
                                    let active = self.rtu_port == *p;
                                    dark_btn(
                                        ("m-port-chip", i),
                                        p.clone(),
                                        if active { BtnStyle::Primary } else { BtnStyle::Normal },
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.rtu_port = p_c.clone();
                                        cx.notify();
                                    }))
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(90.0))
                                .text_right()
                                .text_xs()
                                .text_color(rgb(0x94a3b8))
                                .child("串口参数"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .gap_1p5()
                                .child(
                                    dark_btn("m-baud", format!("{} bps", self.rtu_baud), BtnStyle::Normal)
                                        .flex_1()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let idx = BAUD_RATES
                                                .iter()
                                                .position(|&b| b == this.rtu_baud)
                                                .unwrap_or(1);
                                            this.rtu_baud = BAUD_RATES[(idx + 1) % BAUD_RATES.len()];
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    dark_btn(
                                        "m-db",
                                        format!("数据位 {}", self.rtu_data_bits.short()),
                                        BtnStyle::Normal,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rtu_data_bits = match this.rtu_data_bits {
                                            SerialDataBits::Eight => SerialDataBits::Seven,
                                            SerialDataBits::Seven => SerialDataBits::Eight,
                                        };
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    dark_btn("m-pa", self.rtu_parity.short(), BtnStyle::Normal)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.rtu_parity = match this.rtu_parity {
                                                SerialParity::None => SerialParity::Even,
                                                SerialParity::Even => SerialParity::Odd,
                                                SerialParity::Odd => SerialParity::None,
                                            };
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    dark_btn(
                                        "m-sb",
                                        format!("停止 {}", self.rtu_stop_bits.short()),
                                        BtnStyle::Normal,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rtu_stop_bits = match this.rtu_stop_bits {
                                            SerialStopBits::One => SerialStopBits::Two,
                                            SerialStopBits::Two => SerialStopBits::One,
                                        };
                                        cx.notify();
                                    })),
                                ),
                        ),
                );
        }

        body = body
            .child(self.render_modal_input("m-slave", "从站 ID", EditField::SlaveId, cx))
            .child(self.render_modal_input("m-poll", "轮询周期 (ms)", EditField::PollMs, cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(div().w(px(90.0)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .gap_1p5()
                            .children([100u64, 200, 500, 1000].into_iter().map(|ms| {
                                let active = self.poll_ms_str.trim() == ms.to_string();
                                dark_btn(
                                    ("m-qp", ms as usize),
                                    format!("{}ms", ms),
                                    if active { BtnStyle::Primary } else { BtnStyle::Ghost },
                                )
                                .flex_1()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.poll_ms_str = ms.to_string();
                                    cx.notify();
                                }))
                            })),
                    ),
            )
            .child(self.render_modal_input("m-timeout", "超时时间 (ms)", EditField::TimeoutMs, cx))
            .child(
                div()
                    .pl(px(102.0))
                    .text_xs()
                    .text_color(rgb(0x64748b))
                    .child("点击输入框可直接键盘输入 · Tab 切换下一项 · Esc 关闭"),
            );

        div()
            .id("conn-modal-mask")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x020617cc))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(500.0))
                    .rounded_lg()
                    .bg(rgb(0x111827))
                    .border_1()
                    .border_color(rgb(0x334155))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .bg(rgb(0x0f172a))
                            .border_b_1()
                            .border_color(rgb(0x1e293b))
                            .child(div().text_sm().font_semibold().child("PLC 通讯连接配置"))
                            .child(
                                dark_btn("m-close-x", "关闭", BtnStyle::Ghost).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.show_conn_modal = false;
                                        this.editing_field = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(body)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .px_4()
                            .py_3()
                            .bg(rgb(0x0f172a))
                            .border_t_1()
                            .border_color(rgb(0x1e293b))
                            .child(
                                dark_btn("m-cancel", "取消", BtnStyle::Normal).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.show_conn_modal = false;
                                        this.editing_field = None;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(if is_active {
                                dark_btn("m-disc", "断开连接", BtnStyle::Danger)
                                    .on_click(cx.listener(|this, _, _, cx| this.disconnect_now(cx)))
                            } else {
                                dark_btn("m-connect", "应用并连接 PLC", BtnStyle::Success)
                                    .on_click(cx.listener(|this, _, _, cx| this.connect_now(cx)))
                            }),
                    ),
            )
    }
}

impl Render for PulseScopeApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_frame = self
            .history
            .latest()
            .cloned()
            .or_else(|| preview_frame(&self.table, self.view_idx));
        let is_active = self.source.is_connected_target();

        let (badge_bg, badge_border, badge_fg, badge_text) = match self.conn_state {
            ConnState::Connected => (
                rgb(0x064e3b),
                rgb(0x10b981),
                rgb(0xd1fae5),
                format!("已连接 · {}", self.source.summary()),
            ),
            ConnState::Connecting => (
                rgb(0x78350f),
                rgb(0xf59e0b),
                rgb(0xfef3c7),
                format!("连接中 · {}", self.source.summary()),
            ),
            ConnState::Error => (
                rgb(0x881337),
                rgb(0xf43f5e),
                rgb(0xfecdd3),
                format!("通讯异常 · {}", self.source.summary()),
            ),
            ConnState::Disconnected => (
                rgb(0x1e293b),
                rgb(0x475569),
                rgb(0x94a3b8),
                "未连接".into(),
            ),
        };

        // 单一数据驱动视图不显示任何预设切换标签
        let mut view_tabs = div().flex().flex_row().items_center().gap_1p5();
        for (idx, v) in self.table.views.iter().enumerate().filter(|_| self.table.views.len() > 1) {
            let active = idx == self.view_idx;
            view_tabs = view_tabs.child(
                dark_btn(
                    ("dyn-view", idx),
                    v.label.clone(),
                    if active { BtnStyle::Primary } else { BtnStyle::Normal },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_view_idx(idx, cx))),
            );
        }

        // 单行极简顶栏
        let top_bar = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .bg(rgb(0x0f172a))
            .border_b_1()
            .border_color(rgb(0x1e293b))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2p5()
                    .child(div().text_sm().font_bold().child("PulseScope"))
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(badge_bg)
                            .border_1()
                            .border_color(badge_border)
                            .text_xs()
                            .text_color(badge_fg)
                            .child(badge_text),
                    )
                    .child(view_tabs),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        dark_btn(
                            "top-conn-cfg",
                            "连接配置",
                            if self.show_conn_modal { BtnStyle::Primary } else { BtnStyle::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_conn_modal = !this.show_conn_modal;
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn(
                            "top-drawer-btn",
                            if self.table.is_empty() {
                                "诊断抽屉 (点表/寄存器)".into()
                            } else {
                                format!(
                                    "诊断抽屉 ({}点 · {}流水)",
                                    self.table.effective_rows.len(),
                                    self.history.logs.len()
                                )
                            },
                            if self.show_drawer {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_drawer = !this.show_drawer;
                            if this.show_drawer && this.right_tab == RightTab::Logs {
                                this.log_scroll_handle.scroll_to_bottom();
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        dark_btn("top-ai-snap", "导出 AI 快照", BtnStyle::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| this.export_ai_snapshot(cx))),
                    )
                    .child(
                        dark_btn(
                            "top-pause",
                            if self.paused { "继续" } else { "暂停" },
                            if self.paused { BtnStyle::Primary } else { BtnStyle::Normal },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
                    )
                    .child(
                        dark_btn(
                            "top-conn-toggle",
                            if is_active { "断开" } else { "连接" },
                            if is_active { BtnStyle::Danger } else { BtnStyle::Success },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if is_active {
                                this.disconnect_now(cx);
                            } else {
                                this.connect_now(cx);
                            }
                        })),
                    ),
            );

        // 全宽主区：上区「100% 工艺示意图 + 时序统计」，下区「100% 高示波器波形（可单轨折叠）」
        let workspace = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap_2p5()
            .p_2p5()
            .overflow_hidden()
            .child(schematic::render_schematic(
                active_frame.as_ref(),
                &self.table,
                &self.history.timing,
                &self.status_line,
                cx,
            ))
            .child(waveform::render_waveform(
                &self.history,
                &self.table,
                active_frame.as_ref(),
                self.wave_window,
                self.wave_expanded,
                &self.folded_tracks,
                self.hover_sample,
                self.wave_plot_x_w.clone(),
                cx,
            ));

        let mut root = div()
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                this.handle_key_down(ev, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x0b0f17))
            .text_color(rgb(0xe2e8f0))
            .child(top_bar)
            .child(workspace);

        if self.show_drawer {
            root = root.child(
                div()
                    .absolute()
                    .top(px(46.0))
                    .right_0()
                    .bottom_0()
                    .flex()
                    .flex_col()
                    .child(registers::render_right_drawer(
                        active_frame.as_ref(),
                        &self.table,
                        &self.history,
                        self.right_tab,
                        self.allow_live_write,
                        self.log_filter,
                        &self.log_scroll_handle,
                        cx,
                    )),
            );
        }

        if self.show_conn_modal {
            root = root.child(self.render_conn_modal(cx));
        }

        root
    }
}
