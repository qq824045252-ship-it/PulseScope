mod registers;
mod schematic;
mod waveform;
mod wizard;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use gpui_kit::base::StyledExt;
use gpui_kit::*;
use tokio::sync::mpsc;

use crate::ai_bridge::AiBridge;
use crate::debug_entry::DebugEntry;
use crate::decoder::{decode_frame_at, preview_frame, probe_frame_at};
use crate::excel::{export_bms_template_xlsx, load_bms_excel};
use crate::history::HistoryRing;
use crate::modbus_sim::ModbusSimHandle;
use crate::model::{
    BmsPointTable, ConnState, DecodedFrame, LogFilter, SerialDataBits, SerialParity, SerialStopBits,
    SourceConfig,
};
use crate::poller::{PollerCmd, PollerEvent, RAW_SCAN_DEFAULT_COUNT, RAW_SCAN_MAX_COUNT, RAW_SCAN_START, list_serial_ports, spawn_poller};
use crate::recorder::{
    ProjectEntry, REC_VERSION, RecHeader, RecSession, default_recording_path_for,
    export_project_bundle, format_rel_ms, playback_step_wait_ms, project_dir_for,
    pulsescope_projects_root, scan_projects,
};
use crate::wizard::{PointSlotKind, WizardProfile};

const PLAYBACK_SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 2.0, 5.0];
const PLAYBACK_WARMUP_MS: u64 = 60_000;

/// UI 侧纯内存回放控制器：与 poller 线程彻底解耦，Seek / 单步 / 改点表重解码微秒级同步完成。
pub struct PlaybackState {
    pub session: RecSession,
    pub file_name: String,
    pub cursor: usize,
    pub paused: bool,
    pub speed: f32,
    pub loop_enabled: bool,
    pub last_wall_tick: Instant,
    /// 累计待消费的墙钟毫秒数（支持高倍速单拍推进多帧，消除 33ms 节拍器量化漂移）
    pub accum_ms: f64,
    pub dragging_seek: bool,
    pub last_drag_preview: Instant,
}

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
    /// 波形坐标轴周期（秒，可直接输入任意正整数）
    WaveWindow,
    /// 回放 Modbus TCP 模拟信号源监听地址（如 127.0.0.1:5201 / 0.0.0.0:5201）
    SimBindAddr,
    /// 配置引导：除尘器完整名称（必填）
    WizBaghouseName,
    /// 配置引导：第 N 路名称 / 规模 / 寄存器地址
    WizLaneName(usize),
    WizChamberCount(usize),
    WizValveCount(usize),
    WizPoppetOnAddr(usize),
    WizPoppetOffAddr(usize),
    WizPoppetOpenAddr(usize),
    WizPoppetCloseAddr(usize),
    WizMismatchMs(usize),
    WizChamberAddr(usize),
    WizPulseAddr(usize),
    /// 点表抽屉内按单点覆写寄存器号：(lane_idx, slot_kind, 1-based 点序号)
    WizPointAddr(usize, PointSlotKind, u16),
    WizAnalogName(usize),
    WizAnalogAddr(usize),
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
        BtnStyle::Normal => (rgb(0x22252b), rgb(0x333740), rgb(0xe6e8ec), rgb(0x2a2e36)),
        BtnStyle::Primary => (rgb(0x323741), rgb(0x4b5260), rgb(0xf3f4f6), rgb(0x3d4350)),
        BtnStyle::Success => (rgb(0x143326), rgb(0x2f8f63), rgb(0x86efac), rgb(0x1a4232)),
        BtnStyle::Danger => (rgb(0x3d1822), rgb(0xc84b63), rgb(0xfecdd3), rgb(0x4f1e2b)),
        BtnStyle::Ghost => (rgb(0x181a1e), rgb(0x282b32), rgb(0x9ea4b0), rgb(0x22252b)),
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

/// 上传（导入 Excel）图标 SVG（内联，无需额外资源包）
#[allow(dead_code)]
pub const ICON_IMPORT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12"/><path d="m17 8-5-5-5 5"/><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/></svg>"##;

/// 下载（导出标准模板）图标 SVG
#[allow(dead_code)]
pub const ICON_EXPORT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 15V3"/><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/></svg>"##;

/// AI 诊断快照（导出 JSON 文件）图标 SVG
#[allow(dead_code)]
pub const ICON_AI_SNAPSHOT_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2z"/><path d="M14 2v5a1 1 0 0 0 1 1h5"/><path d="M12 18v-6"/><path d="m9 15 3 3 3-3"/></svg>"##;

/// 折叠轨道图标 SVG（向上收起箭头）
pub const ICON_FOLD_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m18 15-6-6-6 6"/></svg>"##;

/// 不启用轨道图标 SVG（圆圈斜杠 / 禁用）
pub const ICON_DISABLE_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m4.9 4.9 14.2 14.2"/></svg>"##;

/// 收起右侧诊断抽屉图标 SVG（panel-right-close）
pub const ICON_COLLAPSE_DRAWER_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/><path d="m8 9 3 3-3 3"/></svg>"##;

/// 纯图标按钮（带悬停提示），用于诊断抽屉顶部工具位
pub fn icon_btn(
    id: impl Into<ElementId>,
    icon_svg: &'static [u8],
    tip: &'static str,
    style: BtnStyle,
) -> Stateful<Div> {
    let (bg, border, fg, hover_bg) = match style {
        BtnStyle::Normal => (rgb(0x22252b), rgb(0x333740), rgb(0xe6e8ec), rgb(0x2a2e36)),
        BtnStyle::Primary => (rgb(0x323741), rgb(0x4b5260), rgb(0xf3f4f6), rgb(0x3d4350)),
        BtnStyle::Success => (rgb(0x143326), rgb(0x2f8f63), rgb(0x86efac), rgb(0x1a4232)),
        BtnStyle::Danger => (rgb(0x3d1822), rgb(0xc84b63), rgb(0xfecdd3), rgb(0x4f1e2b)),
        BtnStyle::Ghost => (rgb(0x181a1e), rgb(0x282b32), rgb(0x9ea4b0), rgb(0x22252b)),
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(26.0))
        .h(px(24.0))
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
        })
        .child(svg().data(icon_svg).size(px(14.0)).text_color(fg))
}

pub struct PulseScopeApp {
    pub focus_handle: FocusHandle,
    pub editing_field: Option<EditField>,
    /// 原生系统输入法（IME 中文拼写）未上屏预编辑区 UTF-8 字节范围
    pub ime_marked_range: Option<std::ops::Range<usize>>,
    pub table: BmsPointTable,
    pub view_idx: usize,
    pub source: SourceConfig,
    pub conn_state: ConnState,
    pub log_filter: LogFilter,
    pub paused: bool,
    pub allow_live_write: bool,
    /// 波形坐标轴周期（秒）
    pub wave_period_secs: u64,
    /// 坐标轴周期输入框文本（编辑态使用；非编辑态显示 wave_period_secs）
    pub wave_window_input: String,
    pub wave_expanded: bool,
    pub folded_tracks: BTreeSet<String>,
    pub hover_sample: Option<usize>,
    pub wave_plot_x_w: Rc<Cell<(f32, f32, f32)>>,
    // 右侧浮动诊断抽屉（默认收起）+ 流水自动滚底句柄 + 居中连接浮层
    pub show_drawer: bool,
    pub right_tab: RightTab,
    /// 原始寄存器抽屉读取个数（起始固定 40001，默认 31 即 40001-40031，最大 301 即 40001-40301）
    pub raw_scan_count: u16,
    /// 原始寄存器抽屉显示模式：false=数值 (DEC/HEX)，true=Bool (16-bit 0..15)
    pub raw_reg_bool_mode: bool,
    /// 原始寄存器抽屉数据源：false=默认原始寄存器（40001 起），true=仅显示除尘器点位关联寄存器
    pub raw_reg_show_table_only: bool,
    /// 点表抽屉内已展开逐点编辑的信号分组集合：(lane_idx, slot_kind)
    pub expanded_slots: BTreeSet<(usize, PointSlotKind)>,
    pub log_scroll_handle: ScrollHandle,
    pub schematic_scroll_handle: ScrollHandle,
    /// 多轨波形时间轴回看偏移（ms）：0 表示紧跟最新实时帧，>0 表示向左回看历史
    pub wave_pan_ms: u64,
    pub wave_dragging: bool,
    pub wave_drag_start_x: f32,
    pub wave_drag_start_pan_ms: u64,
    pub show_conn_modal: bool,
    // 方案 B 三步紧凑引导配置弹窗状态与通用点表地址字典
    pub show_wizard_modal: bool,
    /// 用户是否已通过配置引导或标准配置锁定架构（锁定后导入通用 .xlsx 只预填对应地址，绝不覆盖路数与在线/离线模式）
    pub wizard_structure_locked: bool,
    pub wizard_step: usize,
    pub wizard_lane_idx: usize,
    pub wizard_profile: WizardProfile,
    pub wizard_error: Option<String>,
    pub playback_error: Option<String>,
    pub point_dict: Option<BmsPointTable>,
    /// 尚未应用点表时配置引导的临时只读探测帧（不进入历史曲线）
    pub probe_frame: Option<DecodedFrame>,
    /// 最近一次下发给 poller 的向导临时探测地址集（用于去重，避免每帧重复发送）
    pub last_probe_addrs: Vec<u16>,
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
    // 录制状态（由 poller 后台线程回报）
    pub rec_active: bool,
    pub rec_frames: u64,
    pub rec_duration_ms: u64,
    pub rec_range_label: String,
    pub rec_path: Option<PathBuf>,
    // 回放状态（UI 侧纯内存控制，进入回放自动断开 poller 保证只读）
    pub playback: Option<PlaybackState>,
    pub playback_running: Arc<AtomicBool>,
    pub seek_bar_x_w: Rc<Cell<(f32, f32)>>,
    // 回放 Modbus TCP 模拟信号源（极简地址框 + 单开关）
    pub sim_bind_input: String,
    pub sim_server: Option<ModbusSimHandle>,
    /// 模拟源客户端连入/断开唤醒通道（回放暂停时也能即时刷新顶栏连接数）
    pub sim_wake_tx: mpsc::UnboundedSender<()>,
    // 顶部三区浮层状态（项目菜单 / 回放下拉 / 模拟输出地址配置）
    pub show_project_popover: bool,
    pub show_playback_popover: bool,
    pub show_sim_popover: bool,
    pub scanned_projects: Vec<ProjectEntry>,
    pub selected_playback_project: Option<String>,
    /// 动态记录顶栏「回放」与「模拟输出」按钮屏幕位置 (origin_x, width)，使下拉浮层严格贴齐按钮正下方
    pub playback_btn_rect: Rc<Cell<(f32, f32)>>,
    pub sim_btn_rect: Rc<Cell<(f32, f32)>>,
    // 通讯异常去重：连续失败仅首次写流水，后续只更新状态栏重试计数
    pub last_conn_log_state: Option<ConnState>,
    pub comm_retry_count: u32,
}

const BAUD_RATES: [u32; 6] = [4800, 9600, 19200, 38400, 57600, 115200];

/// 解析波形坐标轴周期（秒）：接受 1..=86400 范围内的正整数秒数
pub fn parse_wave_period_secs(raw: &str) -> Option<u64> {
    let n = raw.trim().parse::<u64>().ok()?;
    if (1..=86_400).contains(&n) {
        Some(n)
    } else {
        None
    }
}

/// 应用新点表时是否保留历史波形：实时连接且已有历史帧时保留（用新点表重新解码），
/// 避免点一次「应用并保存到项目」就把曲线清空重画。
pub(crate) fn should_keep_history_on_apply(connected: bool, frame_count: usize) -> bool {
    connected && frame_count > 0
}

impl PulseScopeApp {
    /// 仅刷新界面内状态（不发送 PollerCmd），供视图与单元测试共用。
    pub fn apply_table_local(&mut self, next_table: BmsPointTable, status_line: String) {
        self.status_line = status_line;
        self.table = next_table;
        self.view_idx = 0;
        self.history.clear_wave();
        self.hover_sample = None;
        self.wave_pan_ms = 0;
        self.wave_dragging = false;
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let debug_entry = DebugEntry::from_process();
        let table = BmsPointTable::default();
        let (cmd_tx, mut ev_rx) = spawn_poller(table.clone());
        let ai_bridge = AiBridge::start(18088);
        let serial_ports = list_serial_ports();
        let default_rtu = serial_ports
            .first()
            .cloned()
            .unwrap_or_else(|| "/dev/ttyUSB0".into());

        // 轻量级回放驱动节拍：仅在 playback_running=true 时每 33ms 唤醒 UI 推进回放帧，空闲零开销
        let playback_running = Arc::new(AtomicBool::new(false));
        let (pb_tx, mut pb_rx) = mpsc::unbounded_channel::<()>();
        let pb_flag = playback_running.clone();
        std::thread::Builder::new()
            .name("pulse-scope-playback-ticker".into())
            .spawn(move || loop {
                if pb_flag.load(Ordering::Relaxed) {
                    if pb_tx.send(()).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(33));
                } else {
                    if pb_tx.is_closed() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
            .ok();

        cx.spawn(async move |this, cx| {
            while pb_rx.recv().await.is_some() {
                let ok = this.update(cx, |app, cx| {
                    app.tick_playback(cx);
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        // 模拟源客户端连入/断开时唤醒 UI 重绘（暂停回放时也能即时刷新顶栏连接数，零轮询开销）
        let (sim_wake_tx, mut sim_wake_rx) = mpsc::unbounded_channel::<()>();
        cx.spawn(async move |this, cx| {
            while sim_wake_rx.recv().await.is_some() {
                let ok = this.update(cx, |_app, cx| {
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            while let Some(ev) = ev_rx.recv().await {
                let ok = this.update(cx, |app, cx| {
                    match ev {
                        PollerEvent::Frame(frame) => {
                            if app.is_playback() {
                                return;
                            }
                            app.conn_state = ConnState::Connected;
                            app.comm_retry_count = 0;
                            app.last_conn_log_state = Some(ConnState::Connected);
                            if app.table.is_empty()
                                && frame.groups.is_empty()
                                && frame.analogs.is_empty()
                                && frame.reg_descs.is_empty()
                            {
                                // 尚未应用点表时的向导临时探测帧：仅用于第 2 步实时读数，不写入历史曲线
                                app.probe_frame = Some(frame);
                            } else {
                                let prev_last_ms = app.history.frames.back().map(|f| f.sample_ms);
                                let new_ms = frame.sample_ms;
                                if app.paused || app.wave_pan_ms > 0 {
                                    if let Some(prev_ms) = prev_last_ms {
                                        let dt = new_ms.saturating_sub(prev_ms);
                                        app.wave_pan_ms = app.wave_pan_ms.saturating_add(dt);
                                    }
                                }
                                if app.history.push_frame(frame) {
                                    app.log_scroll_handle.scroll_to_bottom();
                                }
                                if app.wave_pan_ms > 0 {
                                    let max_pan = app.max_wave_pan_ms();
                                    if app.wave_pan_ms > max_pan {
                                        app.wave_pan_ms = max_pan;
                                    }
                                }
                            }
                            // 向导打开期间持续同步草稿地址（路数/模式/信号类型变化后无需重新输入即可探测）；
                            // sync_wizard_probe 内部按地址集合去重，避免每帧都下发 SetProbeAddrs。
                            if app.show_wizard_modal {
                                app.sync_wizard_probe(cx);
                            }
                        }
                        PollerEvent::ConnState(st, msg) => {
                            if app.is_playback() {
                                app.conn_state = st;
                                return;
                            }
                            app.conn_state = st;
                            if st == ConnState::Error
                                && app.last_conn_log_state == Some(ConnState::Error)
                            {
                                app.comm_retry_count = app.comm_retry_count.saturating_add(1);
                                app.status_line =
                                    format!("{} (连续重试第 {} 次)", msg, app.comm_retry_count);
                            } else {
                                app.comm_retry_count = if st == ConnState::Error { 1 } else { 0 };
                                app.last_conn_log_state = Some(st);
                                app.status_line = msg.clone();
                                app.history.push_info(
                                    chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                    msg,
                                );
                                app.log_scroll_handle.scroll_to_bottom();
                            }
                        }
                        PollerEvent::Status(msg) => {
                            if app.is_playback() {
                                return;
                            }
                            app.status_line = msg.clone();
                            app.history.push_info(
                                chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                msg,
                            );
                            app.log_scroll_handle.scroll_to_bottom();
                        }
                        PollerEvent::Error(err) => {
                            if app.is_playback() {
                                return;
                            }
                            app.status_line = err.clone();
                            app.history.push_info(
                                chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
                                format!("! {}", err),
                            );
                        }
                        PollerEvent::RecStatus {
                            active,
                            frames,
                            duration_ms,
                            range_label,
                            path,
                        } => {
                            app.rec_active = active;
                            app.rec_frames = frames;
                            app.rec_duration_ms = duration_ms;
                            app.rec_range_label = range_label;
                            if path.is_some() {
                                app.rec_path = path;
                            }
                        }
                    }
                    app.sync_ai_bridge();
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut app = Self {
            focus_handle: cx.focus_handle(),
            editing_field: None,
            ime_marked_range: None,
            table,
            view_idx: 0,
            source: SourceConfig::Disconnected,
            conn_state: ConnState::Disconnected,
            log_filter: LogFilter::All,
            paused: false,
            allow_live_write: false,
            wave_period_secs: 30,
            wave_window_input: String::new(),
            wave_expanded: false,
            folded_tracks: BTreeSet::new(),
            hover_sample: None,
            wave_plot_x_w: Rc::new(Cell::new((0.0, 900.0, 300.0))),
            show_drawer: false,
            right_tab: RightTab::Registers,
            raw_scan_count: RAW_SCAN_DEFAULT_COUNT,
            raw_reg_bool_mode: false,
            raw_reg_show_table_only: false,
            expanded_slots: BTreeSet::new(),
            log_scroll_handle: ScrollHandle::new(),
            schematic_scroll_handle: ScrollHandle::new(),
            wave_pan_ms: 0,
            wave_dragging: false,
            wave_drag_start_x: 0.0,
            wave_drag_start_pan_ms: 0,
            show_conn_modal: false,
            show_wizard_modal: false,
            wizard_structure_locked: false,
            wizard_step: 0,
            wizard_lane_idx: 0,
            wizard_profile: WizardProfile::default_single(),
            wizard_error: None,
            playback_error: None,
            point_dict: None,
            probe_frame: None,
            last_probe_addrs: Vec::new(),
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
            status_line: "可先点右上「连接」连接设备，再导入 Excel 点表或手动配置公共点位 · AI 状态接口 127.0.0.1:18088/snapshot".into(),
            history: HistoryRing::new(600, 300),
            cmd_tx,
            rec_active: false,
            rec_frames: 0,
            rec_duration_ms: 0,
            rec_range_label: String::new(),
            rec_path: None,
            playback: None,
            playback_running,
            seek_bar_x_w: Rc::new(Cell::new((0.0, 400.0))),
            sim_bind_input: "127.0.0.1:5201".to_string(),
            sim_server: None,
            sim_wake_tx,
            show_project_popover: false,
            show_playback_popover: false,
            show_sim_popover: false,
            scanned_projects: Vec::new(),
            selected_playback_project: None,
            playback_btn_rect: Rc::new(Cell::new((0.0, 0.0))),
            sim_btn_rect: Rc::new(Cell::new((0.0, 0.0))),
            last_conn_log_state: None,
            comm_retry_count: 0,
        };
        let _ = app.cmd_tx.send(PollerCmd::SetRawScan(Some((
            RAW_SCAN_START,
            app.raw_scan_count,
        ))));
        app.apply_debug_entry(debug_entry, cx);
        app
    }

    /// 应用启动期调试入口（CLI 参数 / 环境变量）：自动导入点表、自动连接 Modbus TCP。
    /// 供无文件对话框的自动化验证使用；未提供任何调试参数时不做任何事。
    pub fn apply_debug_entry(&mut self, entry: DebugEntry, cx: &mut Context<Self>) {
        if !entry.is_active() && entry.warnings.is_empty() {
            return;
        }
        let ts = || chrono::Local::now().format("%H:%M:%S%.3f").to_string();

        for warn in &entry.warnings {
            eprintln!("[PulseScope][debug] warning: {}", warn);
            self.history.push_info(ts(), format!("! 调试入口参数无效: {}", warn));
        }

        if let Some(poll_ms) = entry.poll_ms {
            self.poll_ms_str = poll_ms.to_string();
            eprintln!("[PulseScope][debug] poll_ms={}", poll_ms);
        }

        if let Some(path) = entry.import_excel.as_deref() {
            match load_bms_excel(path) {
                Ok(next_table) => {
                    let count = next_table.effective_rows.len();
                    self.apply_table(next_table, cx);
                    let msg = format!(
                        "调试入口自动导入点表: {} ({} 点)",
                        path.display(),
                        count
                    );
                    eprintln!("[PulseScope][debug] {}", msg);
                    self.history.push_info(ts(), msg);
                }
                Err(err) => {
                    let msg = format!("调试入口自动导入点表失败: {} — {}", path.display(), err);
                    eprintln!("[PulseScope][debug] {}", msg);
                    self.status_line = msg.clone();
                    self.history.push_info(ts(), format!("! {}", msg));
                }
            }
        }

        if let Some(target) = entry.connect_tcp.as_ref() {
            self.proto = ConnProtocol::Tcp;
            self.tcp_host = target.host.clone();
            self.tcp_port_str = target.port.to_string();
            let msg = format!(
                "调试入口自动连接 TCP {}:{}",
                target.host, target.port
            );
            eprintln!("[PulseScope][debug] {}", msg);
            self.history.push_info(ts(), msg);
            self.connect_now(cx);
        }

        cx.notify();
    }

    pub fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if ev.keystroke.key.as_str() == "escape" {
            if self.editing_field.is_some() {
                if self.editing_field == Some(EditField::WaveWindow) {
                    self.wave_window_input = self.wave_period_secs.to_string();
                }
                self.editing_field = None;
                self.ime_marked_range = None;
            } else if self.show_project_popover
                || self.show_playback_popover
                || self.show_sim_popover
            {
                self.close_all_popovers();
            } else if self.show_wizard_modal {
                self.close_wizard(cx);
            } else if self.show_conn_modal {
                self.show_conn_modal = false;
            } else if self.show_drawer {
                self.show_drawer = false;
                self.sync_wizard_probe(cx);
            } else if self.is_playback() {
                self.stop_playback(cx);
                return;
            }
            cx.notify();
            return;
        }
        let Some(field) = self.editing_field else {
            if self.is_playback()
                && !ev.keystroke.modifiers.control
                && !ev.keystroke.modifiers.alt
                && !ev.keystroke.modifiers.platform
            {
                match ev.keystroke.key.as_str() {
                    "space" => {
                        self.playback_toggle_pause(cx);
                    }
                    "left" => {
                        self.playback_step(-1, cx);
                    }
                    "right" => {
                        self.playback_step(1, cx);
                    }
                    _ => {}
                }
            }
            return;
        };
        if ev.keystroke.modifiers.alt {
            return;
        }
        if ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform {
            match ev.keystroke.key.as_str() {
                "v" => {
                    if let Some(item) = cx.read_from_clipboard() {
                        if let Some(text) = item.text() {
                            self.apply_text_insert_for_field(field, &text, cx);
                        }
                    }
                }
                "backspace" => {
                    self.clear_active_field(field, cx);
                }
                _ => {}
            }
            return;
        }
        match ev.keystroke.key.as_str() {
            "enter" => {
                self.ime_marked_range = None;
                if field == EditField::WaveWindow {
                    self.finish_wave_window_edit(cx);
                    self.editing_field = None;
                    cx.notify();
                    return;
                }
                if self.show_drawer
                    && self.right_tab == RightTab::PointTable
                    && !self.show_conn_modal
                    && !self.show_wizard_modal
                {
                    let next = match field {
                        EditField::WizAnalogAddr(i)
                            if i + 1 < self.wizard_profile.analogs.len() =>
                        {
                            EditField::WizAnalogAddr(i + 1)
                        }
                        _ => self.next_drawer_config_field(field),
                    };
                    self.editing_field = Some(next);
                    cx.notify();
                    return;
                }
                self.editing_field = None;
                cx.notify();
                return;
            }
            "tab" => {
                self.ime_marked_range = None;
                if field == EditField::WaveWindow {
                    self.finish_wave_window_edit(cx);
                    self.editing_field = None;
                    cx.notify();
                    return;
                }
                if self.show_wizard_modal {
                    // 向导内按 Tab：按当前步骤可见字段顺序切换焦点，不再直接失焦
                    let next = self.next_wizard_field(field);
                    self.editing_field = Some(next);
                    cx.notify();
                    return;
                }
                if self.show_drawer
                    && self.right_tab == RightTab::PointTable
                    && !self.show_conn_modal
                {
                    let next = self.next_drawer_config_field(field);
                    self.editing_field = Some(next);
                    cx.notify();
                    return;
                }
                let next = self.next_field(field);
                self.editing_field = Some(next);
                cx.notify();
                return;
            }
            "backspace" => {
                self.ime_marked_range = None;
                if let Some(target) = self.field_mut(field) {
                    target.pop();
                }
                self.after_field_edited(field, cx);
                cx.notify();
                return;
            }
            "delete" => {
                self.clear_active_field(field, cx);
                return;
            }
            "up" if is_register_addr_field(field) => {
                self.step_register_field(field, 1, cx);
                return;
            }
            "down" if is_register_addr_field(field) => {
                self.step_register_field(field, -1, cx);
                return;
            }
            _ => {}
        }
        // 可打印字符与中文 IME 上屏统一由 EntityInputHandler::replace_text_in_range 接收，
        // 避免与 KeyDownEvent::key_char 双重触发导致重复输入。
    }

    fn after_field_edited(&mut self, field: EditField, cx: &mut Context<Self>) {
        if field == EditField::WaveWindow {
            self.apply_wave_window_input(cx);
        } else {
            if let EditField::WizAnalogAddr(idx) = field {
                if let Some(a) = self.wizard_profile.analogs.get_mut(idx) {
                    if !a.addr.trim().is_empty() {
                        a.enabled = true;
                    }
                }
            }
            self.wizard_error = None;
            if self.is_config_editor_active() {
                self.sync_wizard_probe(cx);
            }
        }
    }

    /// 模拟量一键顺排填址：以首个已填模拟量地址为起址（均空则默认 40001），
    /// 对已启用行顺次填入 +0/+1/+2...（若全部未启用则先全部启用再顺排）。
    pub(crate) fn autofill_analog_addrs(&mut self, cx: &mut Context<Self>) {
        let base_addr = self
            .wizard_profile
            .analogs
            .iter()
            .find_map(|a| {
                let s = a.addr.trim();
                if s.is_empty() { None } else { Some(s.to_string()) }
            })
            .unwrap_or_else(|| "40001".to_string());
        let any_enabled = self.wizard_profile.analogs.iter().any(|a| a.enabled);
        let mut step = 0i32;
        for a in &mut self.wizard_profile.analogs {
            if !any_enabled {
                a.enabled = true;
            }
            if a.enabled {
                a.addr = if step == 0 {
                    base_addr.clone()
                } else {
                    step_register_addr_str(&base_addr, step)
                };
                step += 1;
            }
        }
        self.ime_marked_range = None;
        self.wizard_error = None;
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    fn clear_active_field(&mut self, field: EditField, cx: &mut Context<Self>) {
        self.ime_marked_range = None;
        if let Some(target) = self.field_mut(field) {
            target.clear();
        }
        self.after_field_edited(field, cx);
        cx.notify();
    }

    fn apply_text_insert_for_field(&mut self, field: EditField, text: &str, cx: &mut Context<Self>) {
        let filtered = filter_text_for_field(field, text);
        if filtered.is_empty() {
            return;
        }
        self.ime_marked_range = None;
        let max_chars = max_chars_for_field(field);
        if let Some(target) = self.field_mut(field) {
            target.push_str(&filtered);
            truncate_to_max_chars(target, max_chars);
        }
        self.after_field_edited(field, cx);
        cx.notify();
    }

    /// 步进寄存器地址（支持纯字址如 40020 -> 40021，以及位址进位如 40020:15 -> 40021:0）。
    pub(crate) fn step_register_field(
        &mut self,
        field: EditField,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        self.ime_marked_range = None;
        let seed_override = match field {
            EditField::WizPointAddr(lane_idx, slot_kind, idx) => self
                .wizard_profile
                .lanes
                .get(lane_idx)
                .map(|l| l.effective_point_addr(slot_kind, idx)),
            _ => None,
        };
        if let Some(target) = self.field_mut(field) {
            let base = if target.trim().is_empty() {
                seed_override.as_deref().unwrap_or("")
            } else {
                target.as_str()
            };
            *target = step_register_addr_str(base, delta);
        }
        self.editing_field = Some(field);
        self.after_field_edited(field, cx);
        cx.notify();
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

    /// 配置引导（2 步定型）内按 Tab 的焦点顺序。
    fn next_wizard_field(&self, cur: EditField) -> EditField {
        let lane_count = self.wizard_profile.lanes.len();
        let mut order: Vec<EditField> = Vec::new();
        if self.wizard_step == 0 {
            order.push(EditField::WizBaghouseName);
            for i in 0..lane_count {
                order.push(EditField::WizLaneName(i));
                order.push(EditField::WizChamberCount(i));
                order.push(EditField::WizValveCount(i));
            }
        }
        if order.is_empty() {
            return cur;
        }
        match order.iter().position(|f| *f == cur) {
            Some(pos) => order[(pos + 1) % order.len()],
            None => order[0],
        }
    }

    /// 点表抽屉「当前配置」内按 Tab / Enter 的焦点顺序：含已展开的逐点地址行。
    fn next_drawer_config_field(&self, cur: EditField) -> EditField {
        let lane_count = self.wizard_profile.lanes.len();
        let lane_idx = self.wizard_lane_idx.min(lane_count.saturating_sub(1));
        let mut order: Vec<EditField> = Vec::new();
        let push_expanded_points = |order: &mut Vec<EditField>, slot: PointSlotKind, count: u16| {
            if self.expanded_slots.contains(&(lane_idx, slot)) {
                for idx in 1..=count {
                    order.push(EditField::WizPointAddr(lane_idx, slot, idx));
                }
            }
        };
        if let Some(lane) = self.wizard_profile.lanes.get(lane_idx) {
            let n_ch = lane.chamber_count.trim().parse::<u16>().unwrap_or(12).clamp(1, 64);
            let n_vl = lane.valve_count.trim().parse::<u16>().unwrap_or(13).clamp(1, 64);
            order.push(EditField::WizChamberCount(lane_idx));
            order.push(EditField::WizValveCount(lane_idx));
            match lane.mode {
                crate::wizard::CleaningMode::Offline => {
                    order.push(EditField::WizPoppetOnAddr(lane_idx));
                    push_expanded_points(&mut order, PointSlotKind::PoppetOn, n_ch);
                    if lane.poppet_action_kind == crate::wizard::PoppetActionKind::DualBit {
                        order.push(EditField::WizPoppetOffAddr(lane_idx));
                        push_expanded_points(&mut order, PointSlotKind::PoppetOff, n_ch);
                    }
                    if lane.poppet_status_kind == crate::wizard::PoppetStatusKind::DualLimit {
                        order.push(EditField::WizPoppetOpenAddr(lane_idx));
                        push_expanded_points(&mut order, PointSlotKind::PoppetOpen, n_ch);
                    }
                    if lane.poppet_status_kind != crate::wizard::PoppetStatusKind::None {
                        order.push(EditField::WizPoppetCloseAddr(lane_idx));
                        push_expanded_points(&mut order, PointSlotKind::PoppetClose, n_ch);
                        order.push(EditField::WizMismatchMs(lane_idx));
                    }
                }
                crate::wizard::CleaningMode::Online => {
                    if lane.chamber_kind != crate::wizard::ChamberSignalKind::None {
                        order.push(EditField::WizChamberAddr(lane_idx));
                        if lane.chamber_kind == crate::wizard::ChamberSignalKind::Bitmap {
                            push_expanded_points(&mut order, PointSlotKind::Chamber, n_ch);
                        }
                    }
                }
            }
            order.push(EditField::WizPulseAddr(lane_idx));
            if lane.pulse_kind == crate::wizard::PulseSignalKind::SharedBitmap {
                push_expanded_points(&mut order, PointSlotKind::Pulse, n_vl);
            }
        }
        for i in 0..self.wizard_profile.analogs.len() {
            order.push(EditField::WizAnalogName(i));
            order.push(EditField::WizAnalogAddr(i));
        }
        if order.is_empty() {
            return cur;
        }
        match order.iter().position(|f| *f == cur) {
            Some(pos) => order[(pos + 1) % order.len()],
            None => order[0],
        }
    }

    fn field_mut(&mut self, field: EditField) -> Option<&mut String> {
        match field {
            EditField::TcpHost => Some(&mut self.tcp_host),
            EditField::TcpPort => Some(&mut self.tcp_port_str),
            EditField::RtuPort => Some(&mut self.rtu_port),
            EditField::SlaveId => Some(&mut self.slave_id_str),
            EditField::PollMs => Some(&mut self.poll_ms_str),
            EditField::TimeoutMs => Some(&mut self.timeout_ms_str),
            EditField::WaveWindow => Some(&mut self.wave_window_input),
            EditField::SimBindAddr => Some(&mut self.sim_bind_input),
            EditField::WizBaghouseName => Some(&mut self.wizard_profile.baghouse_name),
            EditField::WizLaneName(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.name),
            EditField::WizChamberCount(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.chamber_count),
            EditField::WizValveCount(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.valve_count),
            EditField::WizPoppetOnAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.poppet_on_addr),
            EditField::WizPoppetOffAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.poppet_off_addr),
            EditField::WizPoppetOpenAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.poppet_open_addr),
            EditField::WizPoppetCloseAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.poppet_close_addr),
            EditField::WizMismatchMs(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.mismatch_timeout_ms),
            EditField::WizChamberAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.chamber_addr),
            EditField::WizPulseAddr(i) => self.wizard_profile.lanes.get_mut(i).map(|l| &mut l.pulse_addr),
            EditField::WizPointAddr(i, kind, idx) => self
                .wizard_profile
                .lanes
                .get_mut(i)
                .map(|l| l.overrides_for_mut(kind).entry(idx).or_default()),
            EditField::WizAnalogName(i) => self.wizard_profile.analogs.get_mut(i).map(|a| &mut a.name),
            EditField::WizAnalogAddr(i) => self.wizard_profile.analogs.get_mut(i).map(|a| &mut a.addr),
        }
    }

    pub(crate) fn field_value(&self, field: EditField) -> Option<&str> {
        match field {
            EditField::TcpHost => Some(&self.tcp_host),
            EditField::TcpPort => Some(&self.tcp_port_str),
            EditField::RtuPort => Some(&self.rtu_port),
            EditField::SlaveId => Some(&self.slave_id_str),
            EditField::PollMs => Some(&self.poll_ms_str),
            EditField::TimeoutMs => Some(&self.timeout_ms_str),
            EditField::WaveWindow => Some(&self.wave_window_input),
            EditField::SimBindAddr => Some(&self.sim_bind_input),
            EditField::WizBaghouseName => Some(&self.wizard_profile.baghouse_name),
            EditField::WizLaneName(i) => self.wizard_profile.lanes.get(i).map(|l| l.name.as_str()),
            EditField::WizChamberCount(i) => self.wizard_profile.lanes.get(i).map(|l| l.chamber_count.as_str()),
            EditField::WizValveCount(i) => self.wizard_profile.lanes.get(i).map(|l| l.valve_count.as_str()),
            EditField::WizPoppetOnAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.poppet_on_addr.as_str()),
            EditField::WizPoppetOffAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.poppet_off_addr.as_str()),
            EditField::WizPoppetOpenAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.poppet_open_addr.as_str()),
            EditField::WizPoppetCloseAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.poppet_close_addr.as_str()),
            EditField::WizMismatchMs(i) => self.wizard_profile.lanes.get(i).map(|l| l.mismatch_timeout_ms.as_str()),
            EditField::WizChamberAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.chamber_addr.as_str()),
            EditField::WizPulseAddr(i) => self.wizard_profile.lanes.get(i).map(|l| l.pulse_addr.as_str()),
            EditField::WizPointAddr(i, kind, idx) => self
                .wizard_profile
                .lanes
                .get(i)
                .and_then(|l| l.overrides_for(kind).get(&idx))
                .map(|s| s.as_str()),
            EditField::WizAnalogName(i) => self.wizard_profile.analogs.get(i).map(|a| a.name.as_str()),
            EditField::WizAnalogAddr(i) => self.wizard_profile.analogs.get(i).map(|a| a.addr.as_str()),
        }
    }

    pub fn apply_table(&mut self, mut next_table: BmsPointTable, cx: &mut Context<Self>) {
        // 保存为通用点表地址字典，供配置引导按需预填候选地址（不决定在线/离线模式）
        if !next_table.is_empty() {
            self.point_dict = Some(next_table.clone());
        }
        // 默认全部启用：导入后立即按全部分组生成监控视图，
        // 现场不用的分组由用户到诊断抽屉「点表」中关闭。
        next_table.reset_selection(true);
        let status = format!(
            "已加载 {} ({} 点 · {} 个分组已全部启用，可在诊断抽屉「点表」中点击「编辑配置」修改并另存为 .xlsx/.json)",
            next_table.source_name,
            next_table.effective_rows.len(),
            next_table.views.first().map(|v| v.groups.len()).unwrap_or(0)
        );
        let wire = next_table.clone();
        self.apply_table_local(next_table, status);
        if let Some(profile) = WizardProfile::from_point_table(&self.table) {
            self.wizard_profile = profile;
            self.wizard_lane_idx = 0;
        }
        let _ = self.cmd_tx.send(PollerCmd::SetTable(wire));
        if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
            self.playback_seek_commit(cur, cx);
            return;
        }
        self.sync_ai_bridge();
        cx.notify();
    }

    pub fn open_wizard(&mut self, cx: &mut Context<Self>) {
        self.open_wizard_at_step(0, cx);
    }

    /// 打开 2 步结构定型引导并定位到指定步骤。
    pub fn open_wizard_at_step(&mut self, step: usize, cx: &mut Context<Self>) {
        if self.rec_active {
            self.status_line = "录制进行中，请先停止录制再修改结构或点表配置".into();
            cx.notify();
            return;
        }
        if !self.wizard_structure_locked {
            if let Some(profile) = WizardProfile::from_point_table(&self.table) {
                self.wizard_profile = profile;
                self.wizard_lane_idx = 0;
            }
        }
        self.wizard_step = step.min(1);
        self.show_wizard_modal = true;
        self.show_conn_modal = false;
        self.editing_field = None;
        self.wizard_error = None;
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    /// 引导完成定型（不要求先填寄存器号、不要求导入通用表）：
    /// 锁定信号类型与路数规模，关闭弹窗并自动打开右侧「点表」抽屉供手写寄存器号。
    pub fn finish_wizard_structure(&mut self, cx: &mut Context<Self>) {
        self.editing_field = None;
        if let Err(err) = self.wizard_profile.validate_baghouse_name() {
            self.wizard_error = Some(err.to_string());
            self.wizard_step = 0;
            self.editing_field = Some(EditField::WizBaghouseName);
            cx.notify();
            return;
        }
        if let Err(err) = self.wizard_profile.validate_structure() {
            self.wizard_error = Some(err.to_string());
            cx.notify();
            return;
        }
        for (idx, lane) in self.wizard_profile.lanes.iter_mut().enumerate() {
            lane.sanitize_for_locked_structure(idx);
        }
        self.wizard_structure_locked = true;
        self.show_wizard_modal = false;
        self.wizard_error = None;
        self.show_drawer = true;
        self.right_tab = RightTab::PointTable;
        self.wizard_lane_idx = 0;

        // 架构定型完成后立即切换主界面：地址已齐则直接应用生效，地址未齐则清空旧运行点表
        // （主界面将按已定型结构即时预览，彻底清除旧模板残留的提升阀/多余分组）。
        let dict_ref = self.point_dict.as_ref();
        if let Ok((next_table, timeout_ms)) = self.wizard_profile.to_point_table(dict_ref) {
            self.history.mismatch_timeout_ms = timeout_ms;
            let status = format!(
                "已完成 {} 路架构定型并自动生效（可在右侧「点表」继续修改寄存器号或另存为标准配置）",
                self.wizard_profile.lanes.len()
            );
            let wire = next_table.clone();
            self.apply_table_local(next_table, status);
            self.probe_frame = None;
            let _ = self.cmd_tx.send(PollerCmd::SetTable(wire));
            if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
                self.playback_seek_commit(cur, cx);
            } else {
                self.sync_ai_bridge();
            }
        } else {
            let status = format!(
                "已完成 {} 路架构定型：请在右侧「点表」填写寄存器号（或导入通用表自动预填对应地址），再点击「应用生效」",
                self.wizard_profile.lanes.len()
            );
            self.apply_table_local(BmsPointTable::default(), status);
            let _ = self.cmd_tx.send(PollerCmd::SetTable(BmsPointTable::default()));
            if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
                self.playback_seek_commit(cur, cx);
            } else {
                self.sync_ai_bridge();
            }
        }
        self.persist_current_project_metadata();
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    /// 关闭配置引导弹窗，并清空轮询线程的临时探测地址集。
    pub fn close_wizard(&mut self, cx: &mut Context<Self>) {
        self.show_wizard_modal = false;
        self.editing_field = None;
        if !self.is_config_editor_active() {
            self.probe_frame = None;
        }
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    /// 清空轮询线程的临时探测地址集（并重置去重状态）。
    pub fn clear_wizard_probe(&mut self) {
        self.last_probe_addrs.clear();
        let _ = self.cmd_tx.send(PollerCmd::SetProbeAddrs(Vec::new()));
    }

    /// 当前是否处于配置编辑视图（引导弹窗，或右侧「点表」抽屉）。
    pub fn is_config_editor_active(&self) -> bool {
        self.show_wizard_modal || (self.show_drawer && self.right_tab == RightTab::PointTable)
    }

    /// 从当前生效点表重新回填抽屉「当前配置」（放弃未应用的草稿改动）。
    pub fn reload_wizard_profile_from_table(&mut self, cx: &mut Context<Self>) {
        if let Some(profile) = WizardProfile::from_point_table(&self.table) {
            self.wizard_profile = profile;
            self.wizard_lane_idx = 0;
        }
        self.editing_field = None;
        self.wizard_error = None;
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    /// 将当前配置草稿中已填写的地址（含点表字典地址）下发给 poller 做临时只读探测，
    /// 使向导第 2 步或点表抽屉「当前配置」填完地址即可看到实时 DEC/HEX/Bit。
    pub fn sync_wizard_probe(&mut self, _cx: &mut Context<Self>) {
        if !self.is_config_editor_active() {
            self.clear_wizard_probe();
            return;
        }
        let mut addrs: Vec<u16> = self
            .wizard_profile
            .draft_addresses()
            .into_iter()
            .filter(|a| *a >= 40001)
            .collect();
        if let Some(dict) = self.point_dict.as_ref() {
            addrs.extend(dict.all_addresses().into_iter().filter(|a| *a >= 40001));
        }
        addrs.sort_unstable();
        addrs.dedup();
        if addrs == self.last_probe_addrs {
            return;
        }
        self.last_probe_addrs = addrs.clone();
        let _ = self.cmd_tx.send(PollerCmd::SetProbeAddrs(addrs));
    }

    pub fn prefill_wizard_from_dict(&mut self, cx: &mut Context<Self>) {
        let dict = self
            .point_dict
            .clone()
            .or_else(|| (!self.table.is_empty()).then(|| self.table.clone()));
        if let Some(dict) = dict {
            self.wizard_profile.prefill_from_dictionary(&dict);
            self.wizard_error = None;
            self.status_line = format!(
                "已从点表字典「{}」预填候选地址（保持当前离线/在线模式不变）",
                dict.source_name
            );
        } else {
            self.wizard_error = Some("尚未加载点表字典，请先导入 Excel 点表".into());
        }
        cx.notify();
    }

    pub fn import_excel_for_wizard(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Excel 点位表", &["xlsx", "xls"])
            .pick_file()
        {
            match load_bms_excel(&path) {
                Ok(dict) => {
                    let name = dict.source_name.clone();
                    self.wizard_profile.prefill_from_dictionary(&dict);
                    self.point_dict = Some(dict);
                    self.wizard_error = None;
                    self.status_line = format!("已载入点表字典「{}」并预填候选地址", name);
                    self.sync_wizard_probe(cx);
                }
                Err(err) => {
                    self.wizard_error = Some(format!("点表字典读取失败: {}", err));
                }
            }
            cx.notify();
        }
    }

    pub fn apply_wizard_profile(&mut self, cx: &mut Context<Self>) {
        self.editing_field = None;
        let dict_ref = self
            .point_dict
            .as_ref()
            .or_else(|| (!self.table.is_empty()).then_some(&self.table));
        match self.wizard_profile.to_point_table(dict_ref) {
            Ok((next_table, timeout_ms)) => {
                self.history.mismatch_timeout_ms = timeout_ms;
                let status = format!(
                    "已应用{} ({} 点 · {} 路独立监控 · 动作/限位宽限 {}ms)",
                    next_table.source_name,
                    next_table.effective_rows.len(),
                    next_table.group_options.len(),
                    timeout_ms
                );
                let wire = next_table.clone();
                // 实时连接且已有历史帧时：保留波形，用新点表重新解码历史帧（不刷新曲线），
                // 并用 UpdateTable 保留 poller 的寄存器缓存与 tick，避免下一帧从 tick=1 重来。
                let keep_history = should_keep_history_on_apply(
                    self.source.is_connected_target(),
                    self.history.frames.len(),
                );
                if keep_history {
                    self.status_line = status;
                    self.table = next_table;
                    self.history.redecode_with_table(&self.table, self.view_idx);
                    self.hover_sample = None;
                } else {
                    self.apply_table_local(next_table, status);
                }
                self.wizard_structure_locked = true;
                self.show_wizard_modal = false;
                self.wizard_error = None;
                self.probe_frame = None;
                self.clear_wizard_probe();
                self.persist_current_project_metadata();
                let _ = self.cmd_tx.send(if keep_history {
                    PollerCmd::UpdateTable(wire)
                } else {
                    PollerCmd::SetTable(wire)
                });
                if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
                    self.playback_seek_commit(cur, cx);
                } else {
                    self.sync_ai_bridge();
                    cx.notify();
                }
            }
            Err(err) => {
                self.wizard_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    #[allow(dead_code)]
    pub fn save_wizard_json(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("pulsescope_standard_config.json")
            .add_filter("PulseScope 标准配置", &["json"])
            .save_file()
        {
            let json = self.wizard_profile.to_json();
            match std::fs::write(&path, json) {
                Ok(()) => {
                    self.wizard_error = None;
                    self.status_line = format!("已另存为标准配置: {}", path.display());
                }
                Err(err) => {
                    self.wizard_error = Some(format!("另存为标准配置失败: {}", err));
                }
            }
            cx.notify();
        }
    }

    /// 将当前向导中的编辑结果校验并另存为标准 BMS Excel 点位表（.xlsx），
    /// 便于在通用点表基础上修改后沉淀为本厂区专属点表。
    #[allow(dead_code)]
    pub fn save_wizard_xlsx(&mut self, cx: &mut Context<Self>) {
        self.editing_field = None;
        let dict_ref = self
            .point_dict
            .as_ref()
            .or_else(|| (!self.table.is_empty()).then_some(&self.table));
        let next_table = match self.wizard_profile.to_point_table(dict_ref) {
            Ok((t, _)) => t,
            Err(err) => {
                self.wizard_error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name("BMS_通讯地址表.xlsx")
            .add_filter("Excel 工作簿", &["xlsx"])
            .save_file()
        {
            match export_bms_template_xlsx(&next_table, &path) {
                Ok(()) => {
                    self.wizard_error = None;
                    self.status_line = format!("已另存为 Excel 点表: {}", path.display());
                }
                Err(err) => {
                    self.wizard_error = Some(format!("另存为 Excel 失败: {}", err));
                }
            }
            cx.notify();
        }
    }

    pub fn load_wizard_json(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PulseScope 标准配置", &["json"])
            .pick_file()
        {
            match std::fs::read_to_string(&path)
                .map_err(|e| anyhow::anyhow!(e))
                .and_then(|s| WizardProfile::from_json(&s))
            {
                Ok(profile) => {
                    self.wizard_profile = profile;
                    self.wizard_structure_locked = true;
                    self.wizard_lane_idx = 0;
                    self.editing_field = None;
                    self.wizard_error = None;
                    self.status_line = format!(
                        "已载入标准配置「{}」，核对地址后点击「应用生效」",
                        path.file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string())
                    );
                    self.sync_wizard_probe(cx);
                }
                Err(err) => {
                    self.wizard_error = Some(format!("载入标准配置失败: {}", err));
                }
            }
            cx.notify();
        }
    }

    pub fn import_excel(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Excel 点位表", &["xlsx", "xls"])
            .pick_file()
        {
            match load_bms_excel(&path) {
                Ok(next_table) => {
                    if self.wizard_structure_locked {
                        // 架构已由配置引导定型：通用点表仅作为地址字典预填当前在线/离线结构，
                        // 绝不把模板里的提升阀或多余分组覆盖回当前配置！
                        let src_name = next_table.source_name.clone();
                        self.wizard_profile.prefill_from_dictionary(&next_table);
                        self.point_dict = Some(next_table);
                        self.wizard_error = None;
                        self.show_drawer = true;
                        self.right_tab = RightTab::PointTable;
                        if self
                            .wizard_profile
                            .to_point_table(self.point_dict.as_ref())
                            .is_ok()
                        {
                            self.apply_wizard_profile(cx);
                            self.status_line = format!(
                                "已按已定型架构从「{}」预填地址并生效（保持当前在线/离线模式不变）",
                                src_name
                            );
                        } else {
                            self.status_line = format!(
                                "已按已定型架构从「{}」预填可用地址，补全空缺寄存器号后点击「应用生效」",
                                src_name
                            );
                            self.sync_wizard_probe(cx);
                        }
                        cx.notify();
                    } else {
                        let stem_name = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().trim().to_string())
                            .unwrap_or_default();
                        self.apply_table(next_table, cx);
                        if self.wizard_profile.baghouse_name.trim().is_empty()
                            && !stem_name.is_empty()
                        {
                            self.wizard_profile.baghouse_name = stem_name;
                        }
                        self.persist_current_project_metadata();
                    }
                }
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
                Ok(()) => self.status_line = format!("已另存为点表: {}", path.display()),
                Err(err) => self.status_line = format!("另存为失败: {}", err),
            }
            cx.notify();
        }
    }

    /// 一键将当前 AI 诊断快照直接保存到当前项目目录的 snapshots/ 下（零弹窗、统一归档）。
    pub fn save_project_snapshot(&mut self, cx: &mut Context<Self>) {
        self.sync_ai_bridge();
        self.close_all_popovers();
        let proj_dir = project_dir_for(&self.current_baghouse_name());
        let snap_dir = proj_dir.join("snapshots");
        if let Err(err) = std::fs::create_dir_all(&snap_dir) {
            self.status_line = format!("创建快照目录失败: {}", err);
            cx.notify();
            return;
        }
        let fname = format!(
            "snapshot_{}.json",
            chrono::Local::now().format("%Y%m%d_%H%M%S")
        );
        let path = snap_dir.join(&fname);
        match self.ai_bridge.export_to_file(&path) {
            Ok(()) => {
                self.status_line = format!(
                    "已保存诊断快照到项目「{}」: snapshots/{}",
                    self.current_baghouse_name(),
                    fname
                );
            }
            Err(err) => {
                self.status_line = format!("快照保存失败: {}", err);
            }
        }
        cx.notify();
    }

    /// 统一导入外部点表或标准配置（支持 .xlsx / .xls / .json），导入后自动归档到当前项目。
    pub fn import_external_point_file(&mut self, cx: &mut Context<Self>) {
        self.close_all_popovers();
        if self.rec_active {
            self.status_line = "录制进行中，请先停止录制再导入外部点表或配置".into();
            cx.notify();
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("点表或标准配置 (.xlsx / .json)", &["xlsx", "xls", "json"])
            .pick_file()
        else {
            return;
        };
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if is_json {
            match std::fs::read_to_string(&path)
                .map_err(|e| anyhow::anyhow!(e))
                .and_then(|s| WizardProfile::from_json(&s))
            {
                Ok(profile) => {
                    self.wizard_profile = profile;
                    self.wizard_structure_locked = true;
                    self.wizard_lane_idx = 0;
                    self.editing_field = None;
                    self.ime_marked_range = None;
                    self.wizard_error = None;
                    self.show_drawer = true;
                    self.right_tab = RightTab::PointTable;
                    if self
                        .wizard_profile
                        .to_point_table(self.point_dict.as_ref())
                        .is_ok()
                    {
                        self.apply_wizard_profile(cx);
                    } else {
                        self.persist_current_project_metadata();
                        self.sync_wizard_probe(cx);
                        self.status_line = "已导入标准配置到当前项目，补全地址后点击「应用并保存到项目」".into();
                    }
                }
                Err(err) => {
                    self.wizard_error = Some(format!("载入标准配置失败: {}", err));
                }
            }
            cx.notify();
            return;
        }
        match load_bms_excel(&path) {
            Ok(next_table) => {
                if self.wizard_structure_locked {
                    let src_name = next_table.source_name.clone();
                    self.wizard_profile.prefill_from_dictionary(&next_table);
                    self.point_dict = Some(next_table);
                    self.wizard_error = None;
                    self.show_drawer = true;
                    self.right_tab = RightTab::PointTable;
                    if self
                        .wizard_profile
                        .to_point_table(self.point_dict.as_ref())
                        .is_ok()
                    {
                        self.apply_wizard_profile(cx);
                        self.status_line = format!(
                            "已从「{}」导入地址并保存到当前项目",
                            src_name
                        );
                    } else {
                        self.persist_current_project_metadata();
                        self.sync_wizard_probe(cx);
                        self.status_line = format!(
                            "已从「{}」预填可用地址，补全空缺后点击「应用并保存到项目」",
                            src_name
                        );
                    }
                } else {
                    let stem_name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().trim().to_string())
                        .filter(|s| !s.is_empty());
                    if let Some(mut profile) = WizardProfile::from_point_table(&next_table) {
                        if profile.baghouse_name.trim().is_empty() {
                            if let Some(stem) = stem_name {
                                profile.baghouse_name = stem;
                            }
                        }
                        self.wizard_profile = profile;
                        self.wizard_structure_locked = true;
                        self.wizard_lane_idx = 0;
                    }
                    let wire = next_table.clone();
                    self.apply_table_local(
                        next_table,
                        format!("已导入点表并归档到项目: {}", path.display()),
                    );
                    let _ = self.cmd_tx.send(PollerCmd::SetTable(wire));
                    self.persist_current_project_metadata();
                    if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
                        self.playback_seek_commit(cur, cx);
                    } else {
                        self.sync_ai_bridge();
                    }
                }
                cx.notify();
            }
            Err(err) => {
                self.status_line = format!("点表导入失败: {}", err);
                cx.notify();
            }
        }
    }

    #[allow(dead_code)]
    pub fn export_ai_snapshot(&mut self, cx: &mut Context<Self>) {
        self.save_project_snapshot(cx);
    }

    pub fn connect_now(&mut self, cx: &mut Context<Self>) {
        if self.is_playback() {
            self.stop_playback(cx);
        }
        self.editing_field = None;
        self.close_all_popovers();
        // 先连接设备：不再要求先导入点表。此时连接按无点表状态建立，
        // 连接成功后再随时导入通用点表或在配置引导中编辑应用即可。
        self.show_conn_modal = false;
        self.wave_pan_ms = 0;
        self.wave_dragging = false;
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
        // 按当前轮询周期与坐标轴周期确保历史环容量足够（如 50ms 轮询 × 30s 需 616 帧）
        self.history
            .ensure_frame_capacity(self.frames_needed_for_period());
        if self.table.is_empty() {
            // 未应用点表时连接：清空上一次连接留下的波形，避免旧数据串显。
            self.history.clear_wave();
            self.hover_sample = None;
        }
        self.status_line = if self.table.is_empty() {
            format!("正在连接 {} ... 连接后可导入点表或手动配置公共点位", cfg.summary())
        } else {
            format!("正在连接 {} ...", cfg.summary())
        };
        self.sync_ai_bridge();
        let _ = self.cmd_tx.send(PollerCmd::Connect(cfg));
        cx.notify();
    }

    pub fn disconnect_now(&mut self, cx: &mut Context<Self>) {
        self.source = SourceConfig::Disconnected;
        self.conn_state = ConnState::Disconnected;
        self.show_conn_modal = false;
        self.probe_frame = None;
        self.rec_active = false;
        self.paused = false;
        self.wave_dragging = false;
        if self.table.is_empty() {
            self.history.clear_wave();
            self.hover_sample = None;
            self.wave_pan_ms = 0;
        }
        let _ = self.cmd_tx.send(PollerCmd::SetPaused(false));
        let _ = self.cmd_tx.send(PollerCmd::Disconnect);
        self.sync_ai_bridge();
        cx.notify();
    }

    /// 仅冻结/恢复多轨波形曲线视图，不中断后台 PLC 采集、时序统计与 .psrec 录制
    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.paused = !self.paused;
        if !self.paused {
            self.wave_pan_ms = 0;
            self.wave_dragging = false;
            self.hover_sample = None;
        }
        cx.notify();
    }

    fn active_poll_ms(&self) -> u64 {
        if let Some(pb) = self.playback.as_ref() {
            pb.session.header.poll_ms.max(50)
        } else {
            self.poll_ms_str
                .trim()
                .parse::<u64>()
                .unwrap_or(200)
                .max(50)
        }
    }

    fn frames_needed_for_period(&self) -> usize {
        let poll_ms = self.active_poll_ms();
        let period_ms = self.wave_period_secs.max(1).saturating_mul(1000);
        ((period_ms / poll_ms).max(60) as usize).saturating_add(16)
    }

    /// 进入坐标轴周期（秒）编辑态（预填当前值）
    /// 多轨波形滚轮缩放：以光标所在时间点为锚点缩放坐标轴周期（5s..=86400s）。
    pub fn zoom_waveform_at(&mut self, zoom_in: bool, cursor_frac: f32, cx: &mut Context<Self>) {
        let old_secs = self.wave_period_secs.max(1);
        let new_secs = if zoom_in {
            if old_secs <= 10 {
                old_secs.saturating_sub(1).max(5)
            } else {
                ((old_secs as f64) * 0.8).floor().max(5.0) as u64
            }
        } else if old_secs < 10 {
            old_secs + 1
        } else {
            ((old_secs as f64) * 1.25).ceil().min(86_400.0) as u64
        };
        if new_secs == old_secs {
            return;
        }
        let old_ms = old_secs.saturating_mul(1000) as f64;
        let new_ms = new_secs.saturating_mul(1000) as f64;
        // 实时跟随态（未手动左键拖看历史且未暂停/未回放）下缩放：保持右缘紧跟最新实时帧，曲线继续实时滚动；
        // 仅在历史回看态、暂停态或回放态下以光标处时间点为锚点缩放。
        let keep_live_tail = self.wave_pan_ms == 0 && !self.paused && !self.is_playback();
        let next_pan = if keep_live_tail {
            0
        } else {
            let right_weight = (1.0 - cursor_frac.clamp(0.0, 1.0)) as f64;
            (self.wave_pan_ms as f64 + right_weight * (old_ms - new_ms)).max(0.0) as u64
        };
        self.wave_period_secs = new_secs;
        self.wave_window_input = new_secs.to_string();
        let poll_ms = match &self.source {
            SourceConfig::ModbusTcp { poll_ms, .. }
            | SourceConfig::ModbusRtu { poll_ms, .. } => (*poll_ms).max(50),
            SourceConfig::Disconnected => self
                .playback
                .as_ref()
                .map(|p| p.session.header.poll_ms.max(50))
                .unwrap_or(200),
        };
        let needed = ((new_secs.saturating_mul(1000) / poll_ms).max(60) as usize).saturating_add(16);
        self.history.ensure_frame_capacity(needed);
        self.hover_sample = None;
        if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
            self.playback_seek_commit(cur, cx);
            let max_pan = self.max_wave_pan_ms();
            self.wave_pan_ms = next_pan.min(max_pan);
            cx.notify();
            return;
        }
        let max_pan = self.max_wave_pan_ms();
        self.wave_pan_ms = next_pan.min(max_pan);
        cx.notify();
    }

    pub fn max_wave_pan_ms(&self) -> u64 {
        let Some(last) = self.history.frames.back() else {
            return 0;
        };
        let first = self.history.frames.front().map(|f| f.sample_ms).unwrap_or(last.sample_ms);
        let span = last.sample_ms.saturating_sub(first);
        let period_ms = self.wave_period_secs.max(1).saturating_mul(1000);
        span.saturating_sub(period_ms)
    }

    pub fn begin_wave_window_edit(&mut self, cx: &mut Context<Self>) {
        self.wave_window_input = self.wave_period_secs.to_string();
        self.editing_field = Some(EditField::WaveWindow);
        self.hover_sample = None;
        cx.notify();
    }

    /// 按输入框当前文本即时应用坐标轴周期（秒），并按需扩大历史采样环容量；
    /// 回放态下周期变化后立即按新周期重拉预热窗口，避免波形左半段空白。
    pub fn apply_wave_window_input(&mut self, cx: &mut Context<Self>) {
        let Some(secs) = parse_wave_period_secs(&self.wave_window_input) else {
            return;
        };
        if secs == self.wave_period_secs {
            return;
        }
        self.wave_period_secs = secs;
        let needed = self.frames_needed_for_period();
        self.history.ensure_frame_capacity(needed);
        self.hover_sample = None;
        if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
            self.playback_seek_commit(cur, cx);
        }
    }

    /// 结束坐标轴周期编辑：非法/空输入回退到当前有效周期值
    pub fn finish_wave_window_edit(&mut self, cx: &mut Context<Self>) {
        self.apply_wave_window_input(cx);
        self.wave_window_input = self.wave_period_secs.to_string();
    }

    pub fn toggle_wave_expand(&mut self, cx: &mut Context<Self>) {
        self.wave_expanded = !self.wave_expanded;
        cx.notify();
    }

    pub fn toggle_group(&mut self, key: &str, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_groups.contains(key);
        self.table.set_group_enabled(key, enabled);
        self.after_selection_changed(cx);
    }

    pub fn toggle_signal(&mut self, signal: &str, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_signals.contains(signal);
        self.table.set_signal_enabled(signal, enabled);
        self.after_selection_changed(cx);
    }

    pub fn toggle_analog(&mut self, addr: u16, cx: &mut Context<Self>) {
        let enabled = !self.table.enabled_analogs.contains(&addr);
        self.table.set_analog_enabled(addr, enabled);
        self.after_selection_changed(cx);
    }

    /// 一次性启用 / 关闭点表中的全部模拟量，效果与在诊断抽屉「点表」中逐项勾选一致。
    pub fn set_all_analogs_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let addrs: Vec<u16> = self.table.analogs.iter().map(|a| a.addr).collect();
        for addr in addrs {
            self.table.set_analog_enabled(addr, enabled);
        }
        self.after_selection_changed(cx);
    }

    /// 波形轨「不启用」按钮：与诊断抽屉「点表」中取消勾选对应信号/分组效果完全一致。
    pub fn disable_track(&mut self, action: &waveform::DisableAction, cx: &mut Context<Self>) {
        match action {
            waveform::DisableAction::Analog(addr) => {
                self.table.set_analog_enabled(*addr, false);
            }
            waveform::DisableAction::Signal(sig) => {
                self.table.set_signal_enabled(sig, false);
            }
            waveform::DisableAction::Group(key) => {
                self.table.set_group_enabled(key, false);
            }
        }
        self.after_selection_changed(cx);
    }

    /// 启用/取消勾选变化后的统一处理：
    /// 不清空历史曲线，而是用新点表重新解码已有帧（保留原始寄存器与时间戳），
    /// 仅让被取消的轨道隐藏、其余曲线原样保留；同时通知轮询线程只更新点表不重置缓存。
    pub fn sync_ai_bridge(&self) {
        let pb_label = self.playback.as_ref().map(|pb| {
            format!(
                "回放 {} ({}/{})",
                pb.file_name,
                pb.cursor + 1,
                pb.session.len()
            )
        });
        self.ai_bridge.update(
            &self.source,
            self.conn_state,
            &self.table,
            &self.history,
            self.probe_frame.as_ref(),
            pb_label.as_deref(),
        );
        self.sync_sim_server();
    }

    fn current_playback_regs(&self) -> crate::model::RegisterMap {
        if let Some(f) = self.probe_frame.as_ref() {
            return f.registers.clone();
        }
        if let Some(f) = self.history.latest() {
            return f.registers.clone();
        }
        if let Some(pb) = self.playback.as_ref() {
            if !pb.session.is_empty() {
                return pb.session.regs_at(pb.cursor);
            }
        }
        crate::model::RegisterMap::new()
    }

    fn sync_sim_server(&self) {
        if let Some(sim) = self.sim_server.as_ref() {
            let regs = self.current_playback_regs();
            sim.update_regs(&regs);
        }
    }

    fn stop_sim_server(&mut self) {
        if let Some(mut sim) = self.sim_server.take() {
            let addr = sim.bind_addr().to_string();
            sim.stop();
            self.status_line = format!("已停止 Modbus TCP 模拟源 ({})", addr);
        }
    }

    pub fn close_all_popovers(&mut self) {
        self.show_project_popover = false;
        self.show_playback_popover = false;
        self.show_sim_popover = false;
    }

    pub fn current_baghouse_name(&self) -> String {
        let trimmed = self.wizard_profile.baghouse_name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        let src = self.table.source_name.trim();
        if !src.is_empty() {
            let stripped = src
                .strip_suffix(".xlsx")
                .or_else(|| src.strip_suffix(".xls"))
                .unwrap_or(src)
                .trim();
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
        "未命名除尘器".to_string()
    }

    /// 将当前已命名的除尘器配置/点表自动落盘到 ~/Documents/PulseScope/<除尘器名称>/，
    /// 确保项目菜单与回放下拉列表立即可见当前除尘器项目。
    pub fn persist_current_project_metadata(&self) {
        let name = self.wizard_profile.baghouse_name.trim();
        if name.is_empty() {
            return;
        }
        let dir = project_dir_for(name);
        let rec_dir = dir.join("recordings");
        if std::fs::create_dir_all(&rec_dir).is_err() {
            return;
        }
        let safe = crate::recorder::sanitize_project_name(name);
        let cfg_path = dir.join(format!("{}_配置.json", safe));
        let _ = std::fs::write(&cfg_path, self.wizard_profile.to_json());
        if !self.table.is_empty() {
            let xlsx_path = dir.join(format!("{}_点位表.xlsx", safe));
            let _ = export_bms_template_xlsx(&self.table, &xlsx_path);
        }
    }

    pub fn refresh_projects(&mut self) {
        self.persist_current_project_metadata();
        let mut projects = scan_projects();
        let cur = self.current_baghouse_name();
        if cur != "未命名除尘器" && !projects.iter().any(|p| p.name == cur) {
            projects.insert(
                0,
                ProjectEntry {
                    name: cur.clone(),
                    dir: project_dir_for(&cur),
                    has_table: !self.table.is_empty(),
                    events: Vec::new(),
                },
            );
        }
        self.scanned_projects = projects;
        let keep_valid = self.selected_playback_project.as_ref().is_some_and(|sel| {
            self.scanned_projects.iter().any(|p| p.name == *sel)
        });
        if !keep_valid {
            if self.scanned_projects.iter().any(|p| p.name == cur) {
                self.selected_playback_project = Some(cur);
            } else {
                self.selected_playback_project =
                    self.scanned_projects.first().map(|p| p.name.clone());
            }
        }
    }

    pub fn toggle_project_popover(&mut self, cx: &mut Context<Self>) {
        let next = !self.show_project_popover;
        self.close_all_popovers();
        self.show_project_popover = next;
        if next {
            self.refresh_projects();
        }
        cx.notify();
    }

    pub fn toggle_playback_popover(&mut self, cx: &mut Context<Self>) {
        if self.source.is_connected_target() || self.rec_active {
            self.show_playback_popover = false;
            self.status_line = "请先断开 PLC 连接后再进入回放".into();
            cx.notify();
            return;
        }
        let next = !self.show_playback_popover;
        self.close_all_popovers();
        self.playback_error = None;
        self.show_playback_popover = next;
        if next {
            self.refresh_projects();
        }
        cx.notify();
    }

    pub fn toggle_sim_popover(&mut self, cx: &mut Context<Self>) {
        let next = !self.show_sim_popover;
        self.close_all_popovers();
        self.show_sim_popover = next;
        cx.notify();
    }

    pub fn start_new_project(&mut self, cx: &mut Context<Self>) {
        self.close_all_popovers();
        if self.rec_active {
            self.status_line = "录制进行中，请先停止录制再新建项目".into();
            cx.notify();
            return;
        }
        if self.is_playback() {
            self.stop_playback(cx);
        }
        self.wizard_profile = WizardProfile::default_single();
        self.wizard_structure_locked = false;
        self.wizard_lane_idx = 0;
        self.wizard_step = 0;
        self.wizard_error = None;
        self.show_wizard_modal = true;
        self.show_conn_modal = false;
        self.editing_field = Some(EditField::WizBaghouseName);
        self.sync_wizard_probe(cx);
        cx.notify();
    }

    pub fn switch_to_project(&mut self, proj: ProjectEntry, cx: &mut Context<Self>) {
        self.close_all_popovers();
        if self.rec_active {
            self.status_line = "录制进行中，请先停止录制再切换项目".into();
            cx.notify();
            return;
        }
        if self.is_playback() {
            self.stop_playback(cx);
        }
        let mut cfg_path: Option<PathBuf> = None;
        let mut xlsx_path: Option<PathBuf> = None;
        if let Ok(rd) = std::fs::read_dir(&proj.dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext == "json" && cfg_path.is_none() {
                    cfg_path = Some(path);
                } else if (ext == "xlsx" || ext == "xls") && xlsx_path.is_none() {
                    xlsx_path = Some(path);
                }
            }
        }
        if let Some(cfg) = cfg_path.as_ref() {
            match std::fs::read_to_string(cfg)
                .map_err(|e| anyhow::anyhow!(e))
                .and_then(|s| WizardProfile::from_json(&s))
            {
                Ok(mut profile) => {
                    if profile.baghouse_name.trim().is_empty() {
                        profile.baghouse_name = proj.name.clone();
                    }
                    self.wizard_profile = profile;
                    self.wizard_structure_locked = true;
                    self.wizard_lane_idx = 0;
                    if self
                        .wizard_profile
                        .to_point_table(self.point_dict.as_ref())
                        .is_ok()
                    {
                        self.apply_wizard_profile(cx);
                    } else {
                        self.status_line = format!("已切换项目「{}」，可在点表抽屉核对地址", proj.name);
                        cx.notify();
                    }
                    return;
                }
                Err(err) => {
                    self.status_line = format!("载入项目配置失败: {}", err);
                }
            }
        }
        if let Some(xlsx) = xlsx_path.as_ref() {
            match load_bms_excel(xlsx) {
                Ok(next_table) => {
                    self.apply_table(next_table, cx);
                    self.wizard_profile.baghouse_name = proj.name.clone();
                    self.status_line = format!("已切换除尘器项目: {}", proj.name);
                    cx.notify();
                    return;
                }
                Err(err) => {
                    self.status_line = format!("载入项目点位表失败: {}", err);
                }
            }
        } else {
            self.wizard_profile.baghouse_name = proj.name.clone();
            self.status_line = format!("已切换除尘器项目: {}", proj.name);
        }
        cx.notify();
    }

    pub fn export_current_project(&mut self, cx: &mut Context<Self>) {
        self.close_all_popovers();
        self.sync_ai_bridge();
        let name = self.current_baghouse_name();
        let parent = rfd::FileDialog::new()
            .set_directory(pulsescope_projects_root())
            .pick_folder();
        let Some(parent_dir) = parent else {
            return;
        };
        let cfg_json = self.wizard_profile.to_json();
        let snap_json = self.ai_bridge.snapshot_json_string();
        match export_project_bundle(&name, &self.table, &cfg_json, &snap_json, &parent_dir) {
            Ok(out_dir) => {
                self.status_line = format!("已整包导出除尘器项目: {}", out_dir.display());
            }
            Err(err) => {
                self.status_line = format!("项目整包导出失败: {}", err);
            }
        }
        cx.notify();
    }

    pub fn toggle_sim_server(&mut self, cx: &mut Context<Self>) {
        if self.sim_server.is_some() {
            self.stop_sim_server();
            cx.notify();
            return;
        }
        if self.editing_field == Some(EditField::SimBindAddr) {
            self.editing_field = None;
        }
        let bind = self.sim_bind_input.trim().to_string();
        if bind.is_empty() {
            self.status_line = "请输入有效的模拟输出监听地址（例如 127.0.0.1:5201）".into();
            cx.notify();
            return;
        }
        let regs = self.current_playback_regs();
        let wake_tx = self.sim_wake_tx.clone();
        let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = wake_tx.send(());
        });
        match ModbusSimHandle::start_with_waker(&bind, regs, Some(waker)) {
            Ok(handle) => {
                let mode_str = if self.is_playback() { "回放帧" } else { "实时 PLC" };
                self.status_line = format!(
                    "已开启 Modbus TCP 模拟输出: {}（转发{}寄存器，外部主站可直连读 FC03）",
                    handle.bind_addr(),
                    mode_str
                );
                self.sim_server = Some(handle);
            }
            Err(err) => {
                self.status_line = format!("启动模拟输出失败: {}", err);
            }
        }
        cx.notify();
    }

    pub fn is_playback(&self) -> bool {
        self.playback.is_some()
    }

    pub fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.is_playback() {
            self.status_line = "回放模式下不支持录制".into();
            cx.notify();
            return;
        }
        if self.rec_active {
            let _ = self.cmd_tx.send(PollerCmd::StopRecording);
            cx.notify();
            return;
        }
        if !self.source.is_connected_target() {
            self.status_line = "请先连接 PLC 设备后再开始录制".into();
            cx.notify();
            return;
        }
        // 波形暂停仅冻结界面曲线，后台采集与录制始终连续运行
        let baghouse_name = self.current_baghouse_name();
        let path = default_recording_path_for(&baghouse_name);
        let event_name = format!("{} 录制", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        let poll_ms = match &self.source {
            SourceConfig::ModbusTcp { poll_ms, .. }
            | SourceConfig::ModbusRtu { poll_ms, .. } => *poll_ms,
            SourceConfig::Disconnected => 200,
        };
        let header = RecHeader {
            v: REC_VERSION,
            started_at: chrono::Local::now().to_rfc3339(),
            source: self.source.summary(),
            poll_ms,
            mismatch_timeout_ms: self.history.mismatch_timeout_ms,
            table: (!self.table.is_empty()).then(|| self.table.clone()),
            baghouse_name,
            event_name,
        };
        self.rec_path = Some(path.clone());
        let _ = self.cmd_tx.send(PollerCmd::StartRecording { path, header });
        cx.notify();
    }

    pub fn open_playback_dialog(&mut self, cx: &mut Context<Self>) {
        self.close_all_popovers();
        if self.source.is_connected_target() || self.rec_active {
            self.status_line = "请先断开 PLC 连接后再进入回放".into();
            cx.notify();
            return;
        }
        let default_dir = project_dir_for(&self.current_baghouse_name()).join("recordings");
        let mut dialog = rfd::FileDialog::new().add_filter("PulseScope 录制文件", &["psrec"]);
        if default_dir.exists() {
            dialog = dialog.set_directory(default_dir);
        } else {
            let root = pulsescope_projects_root();
            if root.exists() {
                dialog = dialog.set_directory(root);
            }
        }
        if let Some(path) = dialog.pick_file() {
            self.start_playback_from_path(path, cx);
        }
    }

    pub fn start_playback_from_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.source.is_connected_target() || self.rec_active {
            self.show_playback_popover = false;
            self.status_line = "请先断开 PLC 连接后再进入回放".into();
            cx.notify();
            return;
        }
        let session = match RecSession::load(&path) {
            Ok(s) => s,
            Err(err) => {
                let msg = format!("无法回放：{}", err);
                self.status_line = msg.clone();
                self.playback_error = Some(msg);
                self.show_playback_popover = true;
                cx.notify();
                return;
            }
        };

        self.playback_error = None;
        // 进入回放前自动停止录制并物理断开 PLC，保证 100% 只读
        if self.rec_active {
            let _ = self.cmd_tx.send(PollerCmd::StopRecording);
            self.rec_active = false;
        }
        if self.source.is_connected_target() {
            self.source = SourceConfig::Disconnected;
            self.conn_state = ConnState::Disconnected;
            let _ = self.cmd_tx.send(PollerCmd::Disconnect);
        }
        self.allow_live_write = false;
        let _ = self.cmd_tx.send(PollerCmd::SetAllowLiveWrite(false));
        self.show_conn_modal = false;
        self.close_all_popovers();

        let rec_baghouse = session.header.baghouse_name.trim().to_string();
        let switching_project = !rec_baghouse.is_empty()
            && rec_baghouse != self.wizard_profile.baghouse_name.trim();

        // 若当前工作区无点表或正在回放其他项目的录制文件，自动恢复该录制附带的完整点表快照
        if self.table.is_empty() || switching_project {
            if let Some(snap_table) = session.header.table.clone() {
                self.history.mismatch_timeout_ms = session.header.mismatch_timeout_ms;
                self.point_dict = Some(snap_table.clone());
                self.table = snap_table.clone();
                self.view_idx = 0;
                if let Some(mut profile) = WizardProfile::from_point_table(&self.table) {
                    if !rec_baghouse.is_empty() {
                        profile.baghouse_name = rec_baghouse.clone();
                    }
                    self.wizard_profile = profile;
                    self.wizard_structure_locked = true;
                    self.wizard_lane_idx = 0;
                }
                let _ = self.cmd_tx.send(PollerCmd::SetTable(snap_table));
            }
        }
        if !rec_baghouse.is_empty() && self.wizard_profile.baghouse_name.trim().is_empty() {
            self.wizard_profile.baghouse_name = rec_baghouse;
        }
        // 纯原始寄存器录制（无点表）时，自动打开右侧「原始寄存器」抽屉以便直观看到回放数据
        if self.table.is_empty() {
            self.show_drawer = true;
            self.right_tab = RightTab::Registers;
        }

        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let total_frames = session.len();
        let dur_str = format_rel_ms(session.duration_ms());
        self.playback = Some(PlaybackState {
            session,
            file_name: file_name.clone(),
            cursor: 0,
            paused: false,
            speed: 1.0,
            loop_enabled: false,
            last_wall_tick: Instant::now(),
            accum_ms: 0.0,
            dragging_seek: false,
            last_drag_preview: Instant::now(),
        });
        self.playback_running.store(true, Ordering::Relaxed);
        self.status_line = format!("正在回放 {} ({} 帧 · {})", file_name, total_frames, dur_str);
        self.playback_seek_commit(0, cx);
    }

    pub fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.playback_running.store(false, Ordering::Relaxed);
        self.stop_sim_server();
        if let Some(pb) = self.playback.take() {
            self.status_line = format!("已退出回放: {}", pb.file_name);
        }
        self.probe_frame = None;
        self.history.clear_all();
        self.hover_sample = None;
        self.wave_pan_ms = 0;
        self.wave_dragging = false;
        self.sync_ai_bridge();
        cx.notify();
    }

    pub fn playback_toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(pb) = self.playback.as_mut() else {
            return;
        };
        if pb.paused {
            // 若停在末帧按播放，自动从第 0 帧重新播放
            let at_end = pb.cursor + 1 >= pb.session.len();
            pb.paused = false;
            pb.last_wall_tick = Instant::now();
            pb.accum_ms = 0.0;
            self.playback_running.store(true, Ordering::Relaxed);
            if at_end {
                self.playback_seek_commit(0, cx);
                return;
            }
        } else {
            pb.paused = true;
            pb.accum_ms = 0.0;
            self.playback_running.store(false, Ordering::Relaxed);
        }
        cx.notify();
    }

    pub fn playback_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((cur, len)) = self.playback.as_ref().map(|p| (p.cursor, p.session.len())) else {
            return;
        };
        if len == 0 {
            return;
        }
        let target = if delta < 0 {
            cur.saturating_sub((-delta) as usize)
        } else {
            (cur + delta as usize).min(len - 1)
        };
        if let Some(pb) = self.playback.as_mut() {
            pb.paused = true;
        }
        self.playback_running.store(false, Ordering::Relaxed);
        if delta == 1 && target == cur + 1 {
            self.playback_advance_one(target, cx);
        } else {
            self.playback_seek_commit(target, cx);
        }
    }

    pub fn playback_set_speed(&mut self, speed: f32, cx: &mut Context<Self>) {
        if let Some(pb) = self.playback.as_mut() {
            pb.speed = speed;
            pb.last_wall_tick = Instant::now();
            pb.accum_ms = 0.0;
        }
        cx.notify();
    }

    pub fn playback_toggle_loop(&mut self, cx: &mut Context<Self>) {
        if let Some(pb) = self.playback.as_mut() {
            pb.loop_enabled = !pb.loop_enabled;
        }
        cx.notify();
    }

    /// 拖动进度条期间的低开销单帧预览：仅解码当前帧刷新工艺图与原始寄存器，松手后再完整重建 60s 窗口。
    pub fn playback_seek_preview(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(pb) = self.playback.as_mut() else {
            return;
        };
        if pb.session.is_empty() {
            return;
        }
        let target = idx.min(pb.session.len() - 1);
        pb.cursor = target;
        pb.last_drag_preview = Instant::now();
        pb.last_wall_tick = Instant::now();
        let regs = pb.session.regs_at(target);
        let prev = if target > 0 {
            pb.session.regs_at(target - 1)
        } else {
            regs.clone()
        };
        let t_ms = pb.session.t_ms_at(target);
        let ts = pb.session.timestamp_at(target);

        if self.table.is_empty() {
            self.probe_frame = Some(probe_frame_at(&regs, &prev, target as u64 + 1, t_ms, ts));
        } else {
            let frame = decode_frame_at(
                &self.table,
                self.view_idx,
                &regs,
                &prev,
                target as u64 + 1,
                t_ms,
                ts,
            );
            self.probe_frame = None;
            if let Some(last) = self.history.frames.back_mut() {
                *last = frame;
            } else {
                self.history.frames.push_back(frame);
            }
        }
        cx.notify();
    }

    /// Seek / 单步后退 / Loop / 回放态改点表后的完整窗口重建（回溯最近 60s，受 ring 容量封顶）。
    pub fn playback_seek_commit(&mut self, idx: usize, cx: &mut Context<Self>) {
        let (target, window, timestamps) = {
            let Some(pb) = self.playback.as_mut() else {
                return;
            };
            if pb.session.is_empty() {
                return;
            }
            let target = idx.min(pb.session.len() - 1);
            pb.cursor = target;
            pb.dragging_seek = false;
            pb.last_wall_tick = Instant::now();
            pb.accum_ms = 0.0;
            let warmup_ms = self
                .wave_period_secs
                .max(1)
                .saturating_mul(1000)
                .max(PLAYBACK_WARMUP_MS);
            let needed = ((warmup_ms / pb.session.header.poll_ms.max(50)).max(60) as usize)
                .saturating_add(16);
            let cap = self.history.max_frames.max(needed);
            self.history.ensure_frame_capacity(cap);
            let win = pb.session.window_by_duration(target, warmup_ms, cap);
            let tss: Vec<String> = win.iter().map(|(fi, _, _)| pb.session.timestamp_at(*fi)).collect();
            (target, win, tss)
        };

        self.history.clear_all();
        self.hover_sample = None;
        self.wave_pan_ms = 0;
        self.wave_dragging = false;

        if self.table.is_empty() {
            if let Some(((fi, t_ms, regs), ts)) = window.last().zip(timestamps.last()) {
                let prev = if window.len() >= 2 {
                    window[window.len() - 2].2.clone()
                } else {
                    regs.clone()
                };
                self.probe_frame = Some(probe_frame_at(regs, &prev, *fi as u64 + 1, *t_ms, ts.clone()));
            }
        } else {
            self.probe_frame = None;
            let mut prev_regs: Option<crate::model::RegisterMap> = None;
            for ((fi, t_ms, regs), ts) in window.into_iter().zip(timestamps.into_iter()) {
                let prev = prev_regs.as_ref().unwrap_or(&regs);
                let frame = decode_frame_at(
                    &self.table,
                    self.view_idx,
                    &regs,
                    prev,
                    fi as u64 + 1,
                    t_ms,
                    ts,
                );
                self.history.push_frame(frame);
                prev_regs = Some(regs);
            }
            self.log_scroll_handle.scroll_to_bottom();
        }
        let _ = target;
        self.sync_ai_bridge();
        cx.notify();
    }

    fn playback_advance_one(&mut self, next_idx: usize, cx: &mut Context<Self>) {
        let (regs, prev, t_ms, ts) = {
            let Some(pb) = self.playback.as_mut() else {
                return;
            };
            if next_idx >= pb.session.len() {
                return;
            }
            let prev = if next_idx > 0 {
                pb.session.regs_at(next_idx - 1)
            } else {
                pb.session.regs_at(0)
            };
            let regs = pb.session.regs_at(next_idx);
            let t_ms = pb.session.t_ms_at(next_idx);
            let ts = pb.session.timestamp_at(next_idx);
            pb.cursor = next_idx;
            (regs, prev, t_ms, ts)
        };

        if self.table.is_empty() {
            self.probe_frame = Some(probe_frame_at(&regs, &prev, next_idx as u64 + 1, t_ms, ts));
        } else {
            self.probe_frame = None;
            let frame = decode_frame_at(
                &self.table,
                self.view_idx,
                &regs,
                &prev,
                next_idx as u64 + 1,
                t_ms,
                ts,
            );
            if self.history.push_frame(frame) {
                self.log_scroll_handle.scroll_to_bottom();
            }
        }
        self.sync_ai_bridge();
        cx.notify();
    }

    fn tick_playback(&mut self, cx: &mut Context<Self>) {
        // 累计墙钟时间（封顶 500ms 防止休眠唤醒突发跳帧），单次最多推进 16 帧以精确支撑 5x 高倍速
        {
            let Some(pb) = self.playback.as_mut() else {
                self.playback_running.store(false, Ordering::Relaxed);
                return;
            };
            if pb.paused || pb.dragging_seek || pb.session.is_empty() {
                pb.last_wall_tick = Instant::now();
                return;
            }
            let elapsed_ms = (pb.last_wall_tick.elapsed().as_secs_f64() * 1000.0).min(500.0);
            pb.last_wall_tick = Instant::now();
            pb.accum_ms += elapsed_ms;
        }

        let mut progressed = false;
        for _ in 0..16 {
            enum Step {
                Wait,
                Advance(usize),
                LoopRestart,
                Finish,
            }
            let step = {
                let Some(pb) = self.playback.as_mut() else {
                    return;
                };
                let next_idx = pb.cursor + 1;
                if next_idx >= pb.session.len() {
                    if pb.loop_enabled {
                        pb.accum_ms = 0.0;
                        Step::LoopRestart
                    } else {
                        pb.paused = true;
                        pb.accum_ms = 0.0;
                        Step::Finish
                    }
                } else {
                    let dt_ms = pb
                        .session
                        .t_ms_at(next_idx)
                        .saturating_sub(pb.session.t_ms_at(pb.cursor));
                    let wait_ms =
                        playback_step_wait_ms(dt_ms, pb.session.header.poll_ms, pb.speed) as f64;
                    if pb.accum_ms >= wait_ms {
                        pb.accum_ms -= wait_ms;
                        Step::Advance(next_idx)
                    } else {
                        Step::Wait
                    }
                }
            };

            match step {
                Step::Wait => break,
                Step::Advance(next_idx) => {
                    self.playback_advance_one(next_idx, cx);
                    progressed = true;
                }
                Step::LoopRestart => {
                    self.playback_seek_commit(0, cx);
                    return;
                }
                Step::Finish => {
                    self.playback_running.store(false, Ordering::Relaxed);
                    cx.notify();
                    return;
                }
            }
        }
        if progressed {
            self.sync_ai_bridge();
            cx.notify();
        }
    }

    fn render_playback_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(pb) = self.playback.as_ref() else {
            return div().into_any_element();
        };
        let total = pb.session.len();
        let cursor = pb.cursor;
        let cur_ms = pb.session.t_ms_at(cursor);
        let total_ms = pb.session.duration_ms();
        let ratio = if total <= 1 {
            1.0f32
        } else {
            (cursor as f32 / (total - 1) as f32).clamp(0.0, 1.0)
        };
        let seek_rect_for_paint = self.seek_bar_x_w.clone();
        let seek_rect_for_down = self.seek_bar_x_w.clone();
        let seek_rect_for_move = self.seek_bar_x_w.clone();
        let total_for_down = total;
        let total_for_move = total;

        let mut speed_btns = div().flex().flex_row().items_center().gap_1();
        for spd in PLAYBACK_SPEEDS {
            let active = (pb.speed - spd).abs() < 0.01;
            let label = if (spd - spd.round()).abs() < 0.01 {
                format!("{}x", spd as i32)
            } else {
                format!("{}x", spd)
            };
            speed_btns = speed_btns.child(
                dark_btn(
                    ("pb-spd", (spd * 100.0) as usize),
                    label,
                    if active { BtnStyle::Primary } else { BtnStyle::Ghost },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.playback_set_speed(spd, cx))),
            );
        }

        div()
            .id("playback-bar")
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(px(36.0))
            .px_4()
            .bg(rgb(0x181a1e))
            .border_b_1()
            .border_color(rgb(0x3a2a14))
            .child(
                dark_btn(
                    "pb-play-pause",
                    if pb.paused { "▶ 播放" } else { "⏸ 暂停" },
                    if pb.paused { BtnStyle::Success } else { BtnStyle::Primary },
                )
                .on_click(cx.listener(|this, _, _, cx| this.playback_toggle_pause(cx))),
            )
            .child(
                dark_btn("pb-prev", "◀ 上一帧", BtnStyle::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.playback_step(-1, cx))),
            )
            .child(
                dark_btn("pb-next", "下一帧 ▶", BtnStyle::Normal)
                    .on_click(cx.listener(|this, _, _, cx| this.playback_step(1, cx))),
            )
            .child(speed_btns)
            .child(
                dark_btn(
                    "pb-loop",
                    if pb.loop_enabled { "循环:开" } else { "循环:关" },
                    if pb.loop_enabled { BtnStyle::Primary } else { BtnStyle::Ghost },
                )
                .on_click(cx.listener(|this, _, _, cx| this.playback_toggle_loop(cx))),
            )
            .child(
                div()
                    .id("pb-seek-track")
                    .flex_1()
                    .h(px(22.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                            if total_for_down == 0 {
                                return;
                            }
                            let (bx, bw) = seek_rect_for_down.get();
                            if bw <= 1.0 {
                                return;
                            }
                            let frac = ((f32::from(ev.position.x) - bx) / bw).clamp(0.0, 1.0);
                            let idx = ((frac * total_for_down.saturating_sub(1) as f32).round())
                                as usize;
                            if let Some(p) = this.playback.as_mut() {
                                p.dragging_seek = true;
                            }
                            this.playback_seek_preview(idx, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                        let should_preview = this.playback.as_ref().is_some_and(|p| {
                            p.dragging_seek
                                && p.last_drag_preview.elapsed() >= Duration::from_millis(60)
                        });
                        if !should_preview || total_for_move == 0 {
                            return;
                        }
                        let (bx, bw) = seek_rect_for_move.get();
                        if bw <= 1.0 {
                            return;
                        }
                        let frac = ((f32::from(ev.position.x) - bx) / bw).clamp(0.0, 1.0);
                        let idx =
                            ((frac * total_for_move.saturating_sub(1) as f32).round()) as usize;
                        this.playback_seek_preview(idx, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _window, cx| {
                            if let Some(cur) = this
                                .playback
                                .as_ref()
                                .filter(|p| p.dragging_seek)
                                .map(|p| p.cursor)
                            {
                                this.playback_seek_commit(cur, cx);
                            }
                        }),
                    )
                    .child(
                        canvas(
                            move |_bounds, _window, _cx| ratio,
                            move |bounds, ratio, window, _cx| {
                                seek_rect_for_paint
                                    .set((f32::from(bounds.origin.x), f32::from(bounds.size.width)));
                                let track_h = px(6.0);
                                let track_y =
                                    bounds.origin.y + (bounds.size.height - track_h) * 0.5;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(bounds.origin.x, track_y),
                                        size(bounds.size.width, track_h),
                                    ),
                                    rgb(0x22252b),
                                ));
                                let fill_w = px(f32::from(bounds.size.width) * ratio);
                                window.paint_quad(fill(
                                    Bounds::new(point(bounds.origin.x, track_y), size(fill_w, track_h)),
                                    rgb(0xd99b38),
                                ));
                                let max_thumb_off = (f32::from(bounds.size.width) - 10.0).max(0.0);
                                let thumb_x = bounds.origin.x
                                    + px((f32::from(fill_w) - 5.0).clamp(0.0, max_thumb_off));
                                let thumb_y = bounds.origin.y + (bounds.size.height - px(14.0)) * 0.5;
                                window.paint_quad(fill(
                                    Bounds::new(point(thumb_x, thumb_y), size(px(10.0), px(14.0))),
                                    rgb(0xfde6b8),
                                ));
                            },
                        )
                        .w_full()
                        .h_full(),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xf5d08a))
                    .child(format!(
                        "{} / {} · {}/{}",
                        format_rel_ms(cur_ms),
                        format_rel_ms(total_ms),
                        cursor + 1,
                        total
                    )),
            )
            .child(
                dark_btn("pb-exit", "退出回放", BtnStyle::Danger)
                    .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
            )
            .into_any_element()
    }

    fn after_selection_changed(&mut self, cx: &mut Context<Self>) {
        self.history.redecode_with_table(&self.table, self.view_idx);
        self.sync_ai_bridge();
        let _ = self.cmd_tx.send(PollerCmd::UpdateTable(self.table.clone()));
        cx.notify();
    }

    pub fn set_view_idx(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.view_idx = idx;
        if let Some(cur) = self.playback.as_ref().map(|p| p.cursor) {
            self.playback_seek_commit(cur, cx);
            return;
        }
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
        if self.is_playback() {
            return;
        }
        self.allow_live_write = !self.allow_live_write;
        let _ = self.cmd_tx.send(PollerCmd::SetAllowLiveWrite(self.allow_live_write));
        cx.notify();
    }

    pub fn flip_bit(&mut self, addr: u16, bit: u8, cx: &mut Context<Self>) {
        if self.is_playback() {
            return;
        }
        let _ = self.cmd_tx.send(PollerCmd::ManualFlipBit { addr, bit });
        cx.notify();
    }

    pub fn set_raw_scan_count(&mut self, count: u16, cx: &mut Context<Self>) {
        let clamped = count.clamp(1, RAW_SCAN_MAX_COUNT);
        self.raw_scan_count = clamped;
        let _ = self
            .cmd_tx
            .send(PollerCmd::SetRawScan(Some((RAW_SCAN_START, clamped))));
        cx.notify();
    }

    pub fn adjust_word(&mut self, addr: u16, delta: i32, cx: &mut Context<Self>) {
        if self.is_playback() {
            return;
        }
        let cur = self
            .history
            .latest()
            .or(self.probe_frame.as_ref())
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
        let val = self.field_value(field).unwrap_or("").to_string();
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
                    .text_color(rgb(0x9ea4b0))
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
                    .bg(rgb(0x111214))
                    .border_1()
                    .border_color(if active { rgb(0x79c0b8) } else { rgb(0x333740) })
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
                            .text_color(rgb(0x9ea4b0))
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
                                .text_color(rgb(0x9ea4b0))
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
                    .text_color(rgb(0x6e7582))
                    .child("点击输入框可直接键盘输入 · Tab 切换下一项 · Esc 关闭"),
            );

        div()
            .id("conn-modal-mask")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x090a0ccc))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(500.0))
                    .rounded_lg()
                    .bg(rgb(0x181a1e))
                    .border_1()
                    .border_color(rgb(0x333740))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .bg(rgb(0x181a1e))
                            .border_b_1()
                            .border_color(rgb(0x22252b))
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
                            .bg(rgb(0x181a1e))
                            .border_t_1()
                            .border_color(rgb(0x22252b))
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
                                dark_btn("m-connect", "连接设备", BtnStyle::Success)
                                    .on_click(cx.listener(|this, _, _, cx| this.connect_now(cx)))
                            }),
                    ),
            )
    }

    fn render_project_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let cur_name = self.current_baghouse_name();
        let cur_dir = project_dir_for(&cur_name);

        let mut list = div().flex().flex_col().gap_1();
        if self.scanned_projects.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_1p5()
                    .text_xs()
                    .text_color(rgb(0x6e7582))
                    .child("暂无已归档项目，完成配置引导或录制后自动归档"),
            );
        } else {
            for (idx, proj) in self.scanned_projects.iter().enumerate() {
                let is_cur = proj.name == cur_name;
                let proj_clone = proj.clone();
                list = list.child(
                    div()
                        .id(("proj-switch-item", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(if is_cur { rgb(0x22252b) } else { rgb(0x181a1e) })
                        .border_1()
                        .border_color(if is_cur { rgb(0x4b5260) } else { rgb(0x282b32) })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x2a2e36)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.switch_to_project(proj_clone.clone(), cx);
                        }))
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xe6e8ec))
                                .truncate()
                                .child(proj.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x6e7582))
                                .child(format!(
                                    "{} 录制{}",
                                    proj.events.len(),
                                    if proj.has_table { " · 已存点表" } else { "" }
                                )),
                        ),
                );
            }
        }

        div()
            .id("project-popover-card")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(46.0))
            .left(px(16.0))
            .w(px(288.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .bg(rgb(0x181a1e))
            .border_1()
            .border_color(rgb(0x333740))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .pb_1p5()
                    .border_b_1()
                    .border_color(rgb(0x282b32))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0xe6e8ec))
                            .truncate()
                            .child(cur_name),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x6e7582))
                            .truncate()
                            .child(cur_dir.display().to_string()),
                    ),
            )
            .children(self.rec_active.then(|| {
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x3a1c22))
                    .border_1()
                    .border_color(rgb(0x881337))
                    .text_xs()
                    .text_color(rgb(0xfecdd3))
                    .child("录制进行中 · 项目切换与配置修改已锁定")
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        dark_btn("pop-proj-snap", "保存当前诊断快照到项目", BtnStyle::Primary)
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_project_snapshot(cx);
                            })),
                    )
                    .child(
                        dark_btn("pop-proj-import", "导入外部点表 / 配置 (.xlsx / .json)", BtnStyle::Normal)
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.import_external_point_file(cx);
                            })),
                    )
                    .child(
                        dark_btn("pop-proj-wizard", "配置引导 / 修改当前除尘器", BtnStyle::Normal)
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_all_popovers();
                                this.open_wizard(cx);
                            })),
                    )
                    .child(
                        dark_btn("pop-proj-export", "导出整个项目（点表·配置·录制·快照）", BtnStyle::Normal)
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_current_project(cx);
                            })),
                    )
                    .child(
                        dark_btn("pop-proj-new", "+ 新建除尘器项目", BtnStyle::Ghost)
                            .w_full()
                            .justify_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_new_project(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(rgb(0x282b32))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x9ea4b0))
                            .child(format!("已保存项目 ({})", self.scanned_projects.len())),
                    )
                    .child(list),
            )
            .into_any_element()
    }

    fn render_playback_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let cur_baghouse = self.current_baghouse_name();
        let selected_name = self
            .selected_playback_project
            .clone()
            .or_else(|| self.scanned_projects.first().map(|p| p.name.clone()));

        let mut proj_list = div()
            .id("pb-pop-proj-scroll")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(120.0))
            .overflow_y_scroll();
        if self.scanned_projects.is_empty() {
            proj_list = proj_list.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(0x131519))
                    .text_xs()
                    .text_color(rgb(0x6e7582))
                    .child("暂无已保存项目（完成配置引导或导入点表后自动建立项目）"),
            );
        } else {
            for (idx, proj) in self.scanned_projects.iter().enumerate() {
                let active = selected_name.as_deref() == Some(proj.name.as_str());
                let is_cur = proj.name == cur_baghouse;
                let name_clone = proj.name.clone();
                proj_list = proj_list.child(
                    div()
                        .id(("pb-proj-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(if active { rgb(0x282c34) } else { rgb(0x131519) })
                        .border_1()
                        .border_color(if active { rgb(0x4b5260) } else { rgb(0x24272e) })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x2a2e36)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_playback_project = Some(name_clone.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(if active {
                                            rgb(0xf3f4f6)
                                        } else {
                                            rgb(0xd0d4dc)
                                        })
                                        .truncate()
                                        .child(proj.name.clone()),
                                )
                                .child(if is_cur {
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(rgb(0x143326))
                                        .text_xs()
                                        .text_color(rgb(0x86efac))
                                        .child("当前")
                                        .into_any_element()
                                } else {
                                    div().into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x9ea4b0))
                                .child(format!("{} 条", proj.events.len())),
                        ),
                );
            }
        }

        let active_proj = selected_name
            .as_deref()
            .and_then(|n| self.scanned_projects.iter().find(|p| p.name == n));

        let mut event_list = div()
            .id("pb-pop-events-scroll")
            .flex()
            .flex_col()
            .gap_1p5()
            .max_h(px(300.0))
            .overflow_y_scroll();

        if let Some(proj) = active_proj {
            if proj.events.is_empty() {
                event_list = event_list.child(
                    div()
                        .p_3()
                        .rounded_md()
                        .bg(rgb(0x131519))
                        .text_xs()
                        .text_color(rgb(0x6e7582))
                        .child("该项目下暂无录制事件，联机后点击顶栏「● 录制」自动归档。"),
                );
            } else {
                for (idx, ev) in proj.events.iter().enumerate() {
                    let ev_path = ev.path.clone();
                    let empty_rec = ev.frames == 0;
                    let meta = format!(
                        "{} · {} · {} 帧 · {}",
                        ev.started_at,
                        format_rel_ms(ev.duration_ms),
                        ev.frames,
                        ev.source
                    );
                    event_list = event_list.child(
                        div()
                            .id(("pb-ev-card", idx))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .px_2p5()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x131519))
                            .border_1()
                            .border_color(rgb(0x282b32))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x22252b)).border_color(rgb(0x4b5260)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if empty_rec {
                                    this.playback_error = Some(
                                        "该录制为 0 帧（录制期间未收到有效 PLC 数据），无法回放".into(),
                                    );
                                    cx.notify();
                                } else {
                                    this.start_playback_from_path(ev_path.clone(), cx);
                                }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(if empty_rec {
                                                rgb(0x6e7582)
                                            } else {
                                                rgb(0xe6e8ec)
                                            })
                                            .truncate()
                                            .child(ev.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if empty_rec {
                                                rgb(0x6e7582)
                                            } else {
                                                rgb(0xd99b38)
                                            })
                                            .child(if empty_rec { "空录制" } else { "▶ 回放" }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x6e7582))
                                    .truncate()
                                    .child(meta),
                            ),
                    );
                }
            }
        } else {
            event_list = event_list.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x131519))
                    .text_xs()
                    .text_color(rgb(0x6e7582))
                    .child("尚未扫描到除尘器项目录制，可直接点击下方打开外部 .psrec 文件。"),
            );
        }

        let pop_w = 340.0_f32;
        let (bx, bw) = self.playback_btn_rect.get();
        let left_x = if bw > 1.0 {
            (bx + bw - pop_w).max(16.0)
        } else {
            300.0
        };

        let mut pb_card = div()
            .id("playback-popover-card")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(46.0))
            .left(px(left_x))
            .w(px(pop_w))
            .flex()
            .flex_col()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .bg(rgb(0x181a1e))
            .border_1()
            .border_color(rgb(0x333740))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0xe6e8ec))
                            .child(format!("除尘器项目 ({})", self.scanned_projects.len())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x6e7582))
                            .child("选择项目查看录制"),
                    ),
            )
            .child(proj_list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(0x282b32))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0xe6e8ec))
                            .child("录制事件"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x6e7582))
                            .child("按时间倒序 · 点击即播"),
                    ),
            )
            .child(event_list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(rgb(0x282b32))
                    .child(
                        dark_btn("pb-pop-export", "导出当前项目", BtnStyle::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_current_project(cx);
                            })),
                    )
                    .child(
                        dark_btn("pb-pop-open-ext", "打开外部 .psrec...", BtnStyle::Normal)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_playback_dialog(cx);
                            })),
                    ),
            );
        if let Some(err) = self.playback_error.as_deref() {
            pb_card = pb_card.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x3d1822))
                    .border_1()
                    .border_color(rgb(0xc84b63))
                    .text_xs()
                    .text_color(rgb(0xfecdd3))
                    .child(err.to_string()),
            );
        }
        pb_card.into_any_element()
    }

    fn render_sim_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let sim_on = self.sim_server.is_some();
        let sim_clients = self
            .sim_server
            .as_ref()
            .map(|s| s.client_count())
            .unwrap_or(0);
        let editing_sim = self.editing_field == Some(EditField::SimBindAddr);
        let addr_display = if editing_sim {
            format!("{}|", self.sim_bind_input)
        } else {
            self.sim_bind_input.clone()
        };

        let mut addr_input = div()
            .id("pop-sim-addr-input")
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x131519))
            .border_1()
            .border_color(if editing_sim {
                rgb(0x79c0b8)
            } else {
                rgb(0x333740)
            })
            .text_xs()
            .text_color(rgb(0xe6e8ec))
            .child(addr_display);
        if !sim_on {
            addr_input = addr_input.cursor_pointer().on_click(cx.listener(
                |this, _, window, cx| {
                    this.editing_field = Some(EditField::SimBindAddr);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                },
            ));
        }

        let sim_pop_w = 248.0_f32;
        let (sx, sw) = self.sim_btn_rect.get();
        let mut sim_card = div()
            .id("sim-popover-card")
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(46.0))
            .w(px(sim_pop_w));
        sim_card = if sw > 1.0 {
            sim_card.left(px((sx + sw - sim_pop_w).max(16.0)))
        } else {
            sim_card.right(px(120.0))
        };
        sim_card
            .flex()
            .flex_col()
            .gap_2()
            .p_2p5()
            .rounded_lg()
            .bg(rgb(0x181a1e))
            .border_1()
            .border_color(rgb(0x333740))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(rgb(0xe6e8ec))
                            .child("Modbus TCP 模拟输出"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if sim_on {
                                rgb(0x34d399)
                            } else {
                                rgb(0x6e7582)
                            })
                            .child(if sim_on {
                                format!("运行中 · {} 连接", sim_clients)
                            } else {
                                "已关闭".to_string()
                            }),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x9ea4b0))
                    .child("在线或回放时均可对外输出当前寄存器（FC03）"),
            )
            .child(addr_input)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        dark_btn("sim-preset-local", "127.0.0.1:5201", BtnStyle::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sim_server.is_none() {
                                    this.sim_bind_input = "127.0.0.1:5201".into();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        dark_btn("sim-preset-any", "0.0.0.0:5201", BtnStyle::Ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sim_server.is_none() {
                                    this.sim_bind_input = "0.0.0.0:5201".into();
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                dark_btn(
                    "pop-sim-toggle",
                    if sim_on { "停止模拟输出" } else { "启动模拟输出" },
                    if sim_on {
                        BtnStyle::Danger
                    } else {
                        BtnStyle::Success
                    },
                )
                .w_full()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_sim_server(cx))),
            )
            .into_any_element()
    }

}


impl Render for PulseScopeApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editing_field.is_some() && !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        let is_active = self.source.is_connected_target();
        let is_playback = self.is_playback();
        let preview_table = (self.table.is_empty() && self.wizard_structure_locked)
            .then(|| self.wizard_profile.to_preview_point_table());
        let render_table = preview_table.as_ref().unwrap_or(&self.table);
        let active_frame =
            if self.table.is_empty() && !is_active && !is_playback && preview_table.is_none() {
                // 未连接、未回放且未配置点表：不展示任何历史残留帧，回到「先连接设备」引导页。
                None
            } else {
                self.history
                    .latest()
                    .cloned()
                    .or_else(|| preview_frame(render_table, self.view_idx))
            };

        let baghouse_label = self.current_baghouse_name();
        let sim_on = self.sim_server.is_some();
        let sim_clients = self
            .sim_server
            .as_ref()
            .map(|s| s.client_count())
            .unwrap_or(0);
        let sim_port_badge = self
            .sim_bind_input
            .rsplit(':')
            .next()
            .filter(|p| !p.is_empty())
            .map(|p| format!(":{}", p))
            .unwrap_or_else(|| ":5201".to_string());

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

        // 左区：品牌 + 除尘器项目菜单
        let left_zone = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_bold()
                    .text_color(rgb(0xe6e8ec))
                    .child("PulseScope"),
            )
            .child(
                dark_btn(
                    "top-project-btn",
                    format!("{} ⌄", baghouse_label),
                    if self.show_project_popover {
                        BtnStyle::Primary
                    } else {
                        BtnStyle::Normal
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_project_popover(cx))),
            )
            .child(view_tabs);

        // 中区：采集连接 / 录制 / 回放核心工作流
        let mut center_zone = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5();

        if is_playback {
            let pb_name = self
                .playback
                .as_ref()
                .map(|p| p.file_name.clone())
                .unwrap_or_default();
            center_zone = center_zone
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x3a2a14))
                        .border_1()
                        .border_color(rgb(0xd99b38))
                        .text_xs()
                        .text_color(rgb(0xfde6b8))
                        .child(format!("回放中 · {}", pb_name)),
                )
                .child({
                    let pb_rect = self.playback_btn_rect.clone();
                    div()
                        .relative()
                        .child(
                            canvas(
                                move |bounds, _window, _cx| {
                                    pb_rect.set((
                                        f32::from(bounds.origin.x),
                                        f32::from(bounds.size.width),
                                    ));
                                },
                                |_bounds, _, _window, _cx| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(
                            dark_btn(
                                "top-playback-btn",
                                "切换事件 ⌄",
                                if self.show_playback_popover {
                                    BtnStyle::Primary
                                } else {
                                    BtnStyle::Normal
                                },
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_playback_popover(cx))),
                        )
                })
                .child(
                    dark_btn("top-exit-playback", "退出回放", BtnStyle::Danger)
                        .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
                );
        } else {
            if !is_active {
                // 未连接态：高对比灰白主 CTA（清晰引导首次连接，无 AI 霓虹蓝）
                center_zone = center_zone.child(
                    div()
                        .id("top-conn-cta")
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0xe6e8ec))
                        .border_1()
                        .border_color(rgb(0xe6e8ec))
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x111214))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0xffffff)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_all_popovers();
                            this.show_conn_modal = true;
                            if this.show_wizard_modal {
                                this.close_wizard(cx);
                            }
                            cx.notify();
                        }))
                        .child("连接 PLC ⌄"),
                );
            } else {
                // 已连接 / 连接中 / 异常态：分裂式 [● target ⌄ | 断开]
                let (dot_color, conn_bg, conn_bd, conn_fg) = match self.conn_state {
                    ConnState::Connected => (
                        rgb(0x34d399),
                        rgb(0x143326),
                        rgb(0x2f8f63),
                        rgb(0xd1fae5),
                    ),
                    ConnState::Connecting => (
                        rgb(0xd99b38),
                        rgb(0x3a2a14),
                        rgb(0xd99b38),
                        rgb(0xfde6b8),
                    ),
                    ConnState::Error => (
                        rgb(0xf43f5e),
                        rgb(0x3d1822),
                        rgb(0xc84b63),
                        rgb(0xfecdd3),
                    ),
                    ConnState::Disconnected => (
                        rgb(0x6e7582),
                        rgb(0x22252b),
                        rgb(0x333740),
                        rgb(0x9ea4b0),
                    ),
                };
                center_zone = center_zone.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .rounded_md()
                        .border_1()
                        .border_color(conn_bd)
                        .overflow_hidden()
                        .child(
                            div()
                                .id("top-conn-split-cfg")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .bg(conn_bg)
                                .text_xs()
                                .text_color(conn_fg)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_all_popovers();
                                    this.show_conn_modal = !this.show_conn_modal;
                                    if this.show_conn_modal && this.show_wizard_modal {
                                        this.close_wizard(cx);
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .w(px(6.0))
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(dot_color),
                                )
                                .child(format!("{} ⌄", self.source.summary())),
                        )
                        .child(
                            div()
                                .id("top-conn-split-disc")
                                .px_2()
                                .py_1()
                                .bg(rgb(0x22252b))
                                .border_l_1()
                                .border_color(conn_bd)
                                .text_xs()
                                .text_color(rgb(0xfecdd3))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0x3d1822)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.disconnect_now(cx);
                                }))
                                .child("断开"),
                        ),
                );
            }

            if is_active {
                let rec_label = if self.rec_active {
                    format!("■ 停止 {}", format_rel_ms(self.rec_duration_ms))
                } else {
                    "● 录制".to_string()
                };
                center_zone = center_zone.child(
                    dark_btn(
                        "top-rec-toggle",
                        rec_label,
                        if self.rec_active {
                            BtnStyle::Danger
                        } else {
                            BtnStyle::Normal
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_recording(cx))),
                );
            }

            let pb_rect = self.playback_btn_rect.clone();
            center_zone = center_zone.child(
                div()
                    .relative()
                    .child(
                        canvas(
                            move |bounds, _window, _cx| {
                                pb_rect.set((
                                    f32::from(bounds.origin.x),
                                    f32::from(bounds.size.width),
                                ));
                            },
                            |_bounds, _, _window, _cx| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(if is_active {
                        div()
                            .id("top-playback-btn")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0x181a1e))
                            .border_1()
                            .border_color(rgb(0x282b32))
                            .text_xs()
                            .text_color(rgb(0x525866))
                            .cursor_not_allowed()
                            .tooltip(|window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(
                                    "请先断开 PLC 连接后再回放",
                                )
                                .build(window, cx)
                            })
                            .child("▶ 回放 ⌄")
                            .into_any_element()
                    } else {
                        dark_btn(
                            "top-playback-btn",
                            "▶ 回放 ⌄",
                            if self.show_playback_popover {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Normal
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_playback_popover(cx)))
                        .into_any_element()
                    }),
            );
        }

        // 右区：模拟输出硬开关 + 端口配置，以及右侧「寄存器·流水」抽屉开关
        let sim_rect = self.sim_btn_rect.clone();
        let sim_group = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(if sim_on {
                rgb(0x2f8f63)
            } else {
                rgb(0x333740)
            })
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        sim_rect.set((
                            f32::from(bounds.origin.x),
                            f32::from(bounds.size.width),
                        ));
                    },
                    |_bounds, _, _window, _cx| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .id("top-sim-switch")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .bg(if sim_on { rgb(0x143326) } else { rgb(0x22252b) })
                    .text_xs()
                    .text_color(if sim_on { rgb(0x86efac) } else { rgb(0xd0d4dc) })
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sim_server(cx)))
                    .child(if sim_on {
                        format!("模拟输出 ● {}", sim_clients)
                    } else {
                        "模拟输出 ○".to_string()
                    }),
            )
            .child(
                div()
                    .id("top-sim-port-btn")
                    .px_1p5()
                    .py_1()
                    .bg(rgb(0x181a1e))
                    .border_l_1()
                    .border_color(if sim_on {
                        rgb(0x2f8f63)
                    } else {
                        rgb(0x333740)
                    })
                    .text_xs()
                    .text_color(rgb(0x9ea4b0))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x2a2e36)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sim_popover(cx)))
                    .child(sim_port_badge),
            );

        let drawer_label = format!("寄存器·流水 ({})", self.history.logs.len());
        let right_zone = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .child(sim_group)
            .child(
                dark_btn(
                    "top-drawer-btn",
                    drawer_label,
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
                    this.sync_wizard_probe(cx);
                    cx.notify();
                })),
            );

        // 三区极简顶栏（项目 | 采集·录制·回放 | 模拟输出·寄存器流水）
        let top_bar = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .bg(rgb(0x181a1e))
            .border_b_1()
            .border_color(rgb(0x282b32))
            .child(left_zone)
            .child(center_zone)
            .child(right_zone);

        // 全宽主区：上区按实际工况内容动态高度（不跳动），下区无固定限高、自动填满剩余高度
        let mut workspace = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap_2p5()
            .p_2p5()
            .overflow_hidden();
        if !self.wave_expanded {
            workspace = workspace.child(schematic::render_schematic(
                active_frame.as_ref(),
                render_table,
                &self.history,
                &self.status_line,
                is_active || is_playback,
                &self.schematic_scroll_handle,
                cx,
            ));
        }
        workspace = workspace.child(waveform::render_waveform(
            &self.history,
            render_table,
            active_frame.as_ref(),
            self.wave_period_secs,
            self.wave_pan_ms,
            self.wave_dragging,
            is_active && !is_playback,
            self.paused,
            self.editing_field == Some(EditField::WaveWindow),
            &self.wave_window_input,
            self.wave_expanded,
            &self.folded_tracks,
            self.hover_sample,
            self.wave_plot_x_w.clone(),
            cx,
        ));

        let root_seek_rect = self.seek_bar_x_w.clone();
        let root_wave_rect = self.wave_plot_x_w.clone();
        let ime_focus = self.focus_handle.clone();
        let ime_entity = cx.entity();
        let ime_active = self.editing_field.is_some();
        let mut root = div()
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                this.handle_key_down(ev, cx);
            }))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                if this.wave_dragging {
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.wave_dragging = false;
                        cx.notify();
                        return;
                    }
                    let (_, px_w, _) = root_wave_rect.get();
                    if px_w > 1.0 {
                        let dx = f32::from(ev.position.x) - this.wave_drag_start_x;
                        let period_ms = this.wave_period_secs.max(1).saturating_mul(1000);
                        let delta_ms = (dx as f64 / px_w as f64) * (period_ms as f64);
                        let max_pan = this.max_wave_pan_ms();
                        let next_pan = (this.wave_drag_start_pan_ms as f64 + delta_ms)
                            .clamp(0.0, max_pan as f64) as u64;
                        if next_pan != this.wave_pan_ms {
                            this.wave_pan_ms = next_pan;
                            this.hover_sample = None;
                            cx.notify();
                        }
                    }
                    return;
                }
                let Some((dragging, total, ready, cur)) = this.playback.as_ref().map(|p| {
                    (
                        p.dragging_seek,
                        p.session.len(),
                        p.last_drag_preview.elapsed() >= Duration::from_millis(60),
                        p.cursor,
                    )
                }) else {
                    return;
                };
                if !dragging {
                    return;
                }
                // 若用户在窗口外松开左键，回到窗口移动时立即落定，避免 dragging_seek 永久卡住
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.playback_seek_commit(cur, cx);
                    return;
                }
                if !ready || total == 0 {
                    return;
                }
                let (bx, bw) = root_seek_rect.get();
                if bw <= 1.0 {
                    return;
                }
                let frac = ((f32::from(ev.position.x) - bx) / bw).clamp(0.0, 1.0);
                let idx = ((frac * total.saturating_sub(1) as f32).round()) as usize;
                this.playback_seek_preview(idx, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    if this.wave_dragging {
                        this.wave_dragging = false;
                        cx.notify();
                    }
                    if let Some(cur) = this
                        .playback
                        .as_ref()
                        .filter(|p| p.dragging_seek)
                        .map(|p| p.cursor)
                    {
                        this.playback_seek_commit(cur, cx);
                    }
                }),
            )
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x111214))
            .text_color(rgb(0xe6e8ec))
            .child(
                canvas(
                    |_bounds, _window, _cx| {},
                    move |bounds, _, window, cx| {
                        if ime_active && ime_focus.is_focused(window) {
                            window.handle_input(
                                &ime_focus,
                                ElementInputHandler::new(bounds, ime_entity.clone()),
                                cx,
                            );
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(top_bar);

        if is_playback {
            root = root.child(self.render_playback_bar(cx));
        }

        root = root.child(workspace);

        // 预先克隆为自有值，避免不可变借用 self.probe_frame 与后续 render_conn_modal(&mut self) 冲突
        let live_or_probe: Option<DecodedFrame> = active_frame
            .as_ref()
            .filter(|f| !f.is_preview)
            .or(self.probe_frame.as_ref())
            .or(active_frame.as_ref())
            .cloned();

        if self.show_drawer {
            root = root.child(
                div()
                    .absolute()
                    .top(px(if is_playback { 82.0 } else { 46.0 }))
                    .right_0()
                    .bottom_0()
                    .flex()
                    .flex_col()
                    .child(registers::render_right_drawer(
                        self,
                        active_frame.as_ref(),
                        live_or_probe.as_ref(),
                        cx,
                    )),
            );
        }

        if self.show_project_popover || self.show_playback_popover || self.show_sim_popover {
            root = root.child(
                div()
                    .id("popover-dismiss-backdrop")
                    .occlude()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000001))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.close_all_popovers();
                            cx.notify();
                        }),
                    ),
            );
        }
        if self.show_project_popover {
            root = root.child(self.render_project_popover(cx));
        }
        if self.show_playback_popover {
            root = root.child(self.render_playback_popover(cx));
        }
        if self.show_sim_popover {
            root = root.child(self.render_sim_popover(cx));
        }

        if self.show_conn_modal {
            root = root.child(self.render_conn_modal(cx));
        }

        if self.show_wizard_modal {
            root = root.child(wizard::render_wizard_modal(self, live_or_probe.as_ref(), cx));
        }

        root
    }
}

fn is_register_addr_field(field: EditField) -> bool {
    matches!(
        field,
        EditField::WizPoppetOnAddr(_)
            | EditField::WizPoppetOffAddr(_)
            | EditField::WizPoppetOpenAddr(_)
            | EditField::WizPoppetCloseAddr(_)
            | EditField::WizChamberAddr(_)
            | EditField::WizPulseAddr(_)
            | EditField::WizPointAddr(_, _, _)
            | EditField::WizAnalogAddr(_)
    )
}

fn max_chars_for_field(field: EditField) -> usize {
    match field {
        EditField::WaveWindow => 5,
        EditField::WizBaghouseName | EditField::WizLaneName(_) | EditField::WizAnalogName(_) => 64,
        f if is_register_addr_field(f) => 12,
        _ => 48,
    }
}

fn truncate_to_max_chars(s: &mut String, max_chars: usize) {
    if let Some((byte_idx, _)) = s.char_indices().nth(max_chars) {
        s.truncate(byte_idx);
    }
}

fn filter_text_for_field(field: EditField, raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        let c = match field {
            EditField::TcpHost | EditField::SimBindAddr => {
                if ch == '：' { ':' } else { ch }
            }
            f if is_register_addr_field(f) => match ch {
                '：' => ':',
                '。' => '.',
                _ => ch,
            },
            _ => ch,
        };
        let allowed = match field {
            EditField::TcpHost | EditField::SimBindAddr => {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')
            }
            EditField::RtuPort => {
                c.is_ascii_alphanumeric() || matches!(c, '/' | '\\' | '-' | '_' | '.')
            }
            EditField::WaveWindow
            | EditField::TcpPort
            | EditField::SlaveId
            | EditField::PollMs
            | EditField::TimeoutMs
            | EditField::WizChamberCount(_)
            | EditField::WizValveCount(_)
            | EditField::WizMismatchMs(_) => c.is_ascii_digit(),
            f if is_register_addr_field(f) => c.is_ascii_digit() || matches!(c, ':' | '.'),
            EditField::WizBaghouseName | EditField::WizLaneName(_) | EditField::WizAnalogName(_) => {
                !c.is_control()
            }
            _ => false,
        };
        if allowed {
            out.push(c);
        }
    }
    out
}

fn step_register_addr_str(raw: &str, delta: i32) -> String {
    let norm = raw.trim().replace('：', ":").replace('.', ":");
    if norm.is_empty() {
        return "40001".to_string();
    }
    if let Some((word_s, bit_s)) = norm.split_once(':') {
        let word = word_s.trim().parse::<i32>().unwrap_or(40001).clamp(1, 65535);
        let bit = bit_s.trim().parse::<i32>().unwrap_or(0).clamp(0, 15);
        let total = word.saturating_mul(16).saturating_add(bit).saturating_add(delta);
        if total < 16 {
            return "1:0".to_string();
        }
        let next_word = total.div_euclid(16).clamp(1, 65535);
        let next_bit = total.rem_euclid(16);
        format!("{}:{}", next_word, next_bit)
    } else {
        let word = norm.parse::<i32>().unwrap_or(40001);
        let next_word = word.saturating_add(delta).clamp(1, 65535);
        next_word.to_string()
    }
}

fn utf16_to_utf8_offset(s: &str, utf16_offset: usize) -> usize {
    let mut utf16_count = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if utf16_count >= utf16_offset {
            return byte_idx;
        }
        utf16_count += ch.len_utf16();
    }
    s.len()
}

fn utf8_to_utf16_offset(s: &str, utf8_offset: usize) -> usize {
    let clamped = utf8_offset.min(s.len());
    s[..clamped].encode_utf16().count()
}

impl EntityInputHandler for PulseScopeApp {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let field = self.editing_field?;
        let text = self.field_value(field)?;
        let start = utf16_to_utf8_offset(text, range_utf16.start);
        let end = utf16_to_utf8_offset(text, range_utf16.end).max(start);
        *actual_range = Some(utf8_to_utf16_offset(text, start)..utf8_to_utf16_offset(text, end));
        Some(text[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let field = self.editing_field?;
        let text = self.field_value(field)?;
        let end_utf16 = text.encode_utf16().count();
        Some(UTF16Selection {
            range: end_utf16..end_utf16,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let field = self.editing_field?;
        let text = self.field_value(field)?;
        let total = text.encode_utf16().count();
        self.ime_marked_range
            .clone()
            .map(|r| r.start.min(total)..r.end.min(total))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.ime_marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.editing_field else {
            return;
        };
        let filtered = filter_text_for_field(field, new_text);
        let replace_range = range_utf16.or_else(|| self.ime_marked_range.take());
        self.ime_marked_range = None;
        if filtered.is_empty() && replace_range.is_none() {
            return;
        }
        let max_chars = max_chars_for_field(field);
        if let Some(target) = self.field_mut(field) {
            if let Some(r) = replace_range {
                let start = utf16_to_utf8_offset(target, r.start);
                let end = utf16_to_utf8_offset(target, r.end).max(start);
                target.replace_range(start..end, &filtered);
            } else {
                target.push_str(&filtered);
            }
            truncate_to_max_chars(target, max_chars);
        }
        self.after_field_edited(field, cx);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.editing_field else {
            return;
        };
        let filtered = filter_text_for_field(field, new_text);
        let replace_range = range_utf16.or_else(|| self.ime_marked_range.take());
        let max_chars = max_chars_for_field(field);
        let mut next_marked = None;
        if let Some(target) = self.field_mut(field) {
            let (start, end) = if let Some(r) = replace_range {
                let s = utf16_to_utf8_offset(target, r.start);
                let e = utf16_to_utf8_offset(target, r.end).max(s);
                (s, e)
            } else {
                (target.len(), target.len())
            };
            let start_utf16 = utf8_to_utf16_offset(target, start);
            target.replace_range(start..end, &filtered);
            truncate_to_max_chars(target, max_chars);
            if !filtered.is_empty() {
                let total_utf16 = target.encode_utf16().count();
                let end_utf16 = (start_utf16 + filtered.encode_utf16().count()).min(total_utf16);
                if start_utf16 < end_utf16 {
                    next_marked = Some(start_utf16..end_utf16);
                }
            }
        }
        self.ime_marked_range = next_marked;
        self.after_field_edited(field, cx);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            point(bounds.origin.x + px(120.0), bounds.origin.y + px(120.0)),
            size(px(2.0), px(22.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EditField, filter_text_for_field, parse_wave_period_secs, step_register_addr_str,
        truncate_to_max_chars, utf16_to_utf8_offset, utf8_to_utf16_offset,
    };
    use crate::history::HistoryRing;

    #[test]
    fn test_wave_period_secs_accepts_valid_positive_seconds() {
        assert_eq!(parse_wave_period_secs("1"), Some(1));
        assert_eq!(parse_wave_period_secs("30"), Some(30));
        assert_eq!(parse_wave_period_secs(" 300 "), Some(300));
        assert_eq!(parse_wave_period_secs("86400"), Some(86400));
        assert_eq!(parse_wave_period_secs("86401"), None);
        assert_eq!(parse_wave_period_secs("0"), None);
        assert_eq!(parse_wave_period_secs(""), None);
        assert_eq!(parse_wave_period_secs("abc"), None);
        assert_eq!(parse_wave_period_secs("-5"), None);
    }

    #[test]
    fn test_history_capacity_grows_with_custom_wave_window() {
        let mut ring = HistoryRing::new(300, 160);
        ring.ensure_frame_capacity(2000);
        assert_eq!(ring.max_frames, 2000);
        ring.ensure_frame_capacity(60);
        assert_eq!(ring.max_frames, 2000, "缩小窗口不应丢弃已扩容的采样容量");
    }

    #[test]
    fn test_chinese_and_register_addr_input_filters() {
        assert_eq!(
            filter_text_for_field(EditField::WizBaghouseName, "3号高炉出铁场除尘器"),
            "3号高炉出铁场除尘器"
        );
        assert_eq!(
            filter_text_for_field(EditField::WizPulseAddr(0), "40020：5"),
            "40020:5"
        );
        assert_eq!(
            filter_text_for_field(EditField::WizPulseAddr(0), "40020.12abc"),
            "40020.12"
        );
        let mut s = "中文除尘器名称".to_string();
        truncate_to_max_chars(&mut s, 4);
        assert_eq!(s, "中文除尘");
        let u16_off = utf8_to_utf16_offset("3号高炉", "3号".len());
        assert_eq!(utf16_to_utf8_offset("3号高炉", u16_off), "3号".len());
    }

    #[test]
    fn test_apply_table_keeps_history_when_connected_with_frames() {
        use super::should_keep_history_on_apply;
        // 实时连接且已有历史帧：保留波形并用新点表重新解码（不再清空刷新）
        assert!(should_keep_history_on_apply(true, 120));
        // 未连接或尚无历史帧：走原有清空路径
        assert!(!should_keep_history_on_apply(false, 120));
        assert!(!should_keep_history_on_apply(true, 0));
    }

    #[test]
    fn test_step_register_addr_word_and_bit_carry() {
        assert_eq!(step_register_addr_str("", 1), "40001");
        assert_eq!(step_register_addr_str("40020", 1), "40021");
        assert_eq!(step_register_addr_str("40020", -1), "40019");
        assert_eq!(step_register_addr_str("40020:15", 1), "40021:0");
        assert_eq!(step_register_addr_str("40021:0", -1), "40020:15");
        assert_eq!(step_register_addr_str("40020：3", 1), "40020:4");
    }
}
