use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result};

use crate::history::HistoryRing;
use crate::model::{BmsPointTable, ConnState, DecodedFrame, PoppetState, SourceConfig};

/// 面向 AI Agent 的零依赖结构化状态桥接：
/// - 后台监听 `127.0.0.1:18088` 提供 `GET /snapshot` 与 `GET /health`
/// - 支持一键导出 JSON 诊断快照文件，AI 无需截屏 OCR 即可直接分析时序、跳变与异常
#[derive(Clone, Default)]
pub struct AiBridge {
    snapshot_json: Arc<RwLock<String>>,
}

impl AiBridge {
    pub fn start(port: u16) -> Self {
        let bridge = Self {
            snapshot_json: Arc::new(RwLock::new(
                r#"{"status":"standby","message":"尚未加载点表或连接 PLC"}"#.to_string(),
            )),
        };

        let store = bridge.snapshot_json.clone();
        std::thread::Builder::new()
            .name("pulse-scope-ai-bridge".into())
            .spawn(move || {
                let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
                    return;
                };
                for mut stream in listener.incoming().flatten() {
                    let mut buf = [0u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.starts_with("GET /health") {
                        r#"{"ok":true,"service":"PulseScope"}"#.to_string()
                    } else {
                        store
                            .read()
                            .map(|s| s.clone())
                            .unwrap_or_else(|_| r#"{"error":"lock_poisoned"}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            })
            .ok();

        bridge
    }

    pub fn update(
        &self,
        source: &SourceConfig,
        conn_state: ConnState,
        table: &BmsPointTable,
        history: &HistoryRing,
        probe_frame: Option<&DecodedFrame>,
        playback_source: Option<&str>,
    ) {
        let json = build_snapshot_json(
            source,
            conn_state,
            table,
            history,
            probe_frame,
            playback_source,
        );
        if let Ok(mut guard) = self.snapshot_json.write() {
            *guard = json;
        }
    }

    pub fn snapshot_json_string(&self) -> String {
        self.snapshot_json
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "{}".to_string())
    }

    pub fn export_to_file(&self, path: &Path) -> Result<()> {
        let content = self.snapshot_json_string();
        std::fs::write(path, content)
            .with_context(|| format!("写入快照文件失败: {}", path.display()))?;
        Ok(())
    }
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn opt_u64_json(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "null".to_string())
}

fn poppet_code(s: PoppetState) -> &'static str {
    match s {
        PoppetState::None => "none",
        PoppetState::Open => "open_01",
        PoppetState::Closed => "closed_10",
        PoppetState::Transition => "transition_00",
        PoppetState::Conflict => "conflict_11",
    }
}

fn format_frame_compact(f: &DecodedFrame) -> String {
    let analogs = f
        .analogs
        .iter()
        .map(|a| format!(r#"{{"name":"{}","addr":{},"val":{}}}"#, esc(&a.name), a.addr, a.val))
        .collect::<Vec<_>>()
        .join(",");

    let groups = f
        .groups
        .iter()
        .map(|g| {
            let active_chambers = g
                .chambers
                .iter()
                .filter(|c| {
                    c.active_online
                        || c.poppet_state == PoppetState::Closed
                        || c.poppet_state == PoppetState::Transition
                        || c.poppet_state == PoppetState::Conflict
                        || c.coil_state == PoppetState::Closed
                        || c.coil_state == PoppetState::Conflict
                        || c.limit_state == PoppetState::Closed
                        || c.limit_state == PoppetState::Conflict
                })
                .map(|c| {
                    let firing: Vec<String> = c
                        .valves
                        .iter()
                        .filter(|v| v.firing)
                        .map(|v| v.num.to_string())
                        .collect();
                    format!(
                        r#"{{"ch":{},"poppet":"{}","coil":"{}","limit":"{}","firing_valves":[{}]}}"#,
                        c.num,
                        poppet_code(c.poppet_state),
                        poppet_code(c.coil_state),
                        poppet_code(c.limit_state),
                        firing.join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let active_ch_nums = g
                .active_ch_nums
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let active_pulse_vals = g
                .active_pulse_vals
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            format!(
                r#"{{"name":"{}","offline":{},"coil_on_ch":{},"limit_close_ch":{},"active_ch":{},"active_chs":[{}],"pulse_v":{},"pulse_vals":[{}],"conflict":{},"mismatch":{},"active":[{}]}}"#,
                esc(&g.name),
                g.is_offline,
                g.coil_on_ch,
                g.limit_close_ch,
                g.active_ch_num,
                active_ch_nums,
                g.active_pulse_val,
                active_pulse_vals,
                g.has_conflict,
                g.pulse_mismatch,
                active_chambers
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    let anomalies = f
        .anomalies
        .iter()
        .map(|a| format!(r#""{}""#, esc(a)))
        .collect::<Vec<_>>()
        .join(",");

    format!(
        r#"{{"tick":{},"ts":"{}","analogs":[{}],"groups":[{}],"anomalies":[{}]}}"#,
        f.tick,
        esc(&f.timestamp),
        analogs,
        groups,
        anomalies
    )
}

pub fn build_snapshot_json(
    source: &SourceConfig,
    conn_state: ConnState,
    table: &BmsPointTable,
    history: &HistoryRing,
    probe_frame: Option<&DecodedFrame>,
    playback_source: Option<&str>,
) -> String {
    let conn_str = if playback_source.is_some() {
        "playback"
    } else {
        match conn_state {
            ConnState::Disconnected => "disconnected",
            ConnState::Connecting => "connecting",
            ConnState::Connected => "connected",
            ConnState::Error => "error",
        }
    };
    let source_summary = playback_source
        .map(|s| s.to_string())
        .unwrap_or_else(|| source.summary());

    let ranges = table
        .coalesce_read_ranges(8, 120)
        .into_iter()
        .map(|r| format!(r#"{{"start":{},"end":{},"count":{}}}"#, r.start_addr, r.end_addr(), r.count))
        .collect::<Vec<_>>()
        .join(",");

    let fmt_timing = |tm: &crate::history::TimingStats| {
        format!(
            r#"{{"group":"{}","pulse_interval_ms":{},"avg_pulse_interval_ms":{},"pulse_width_ms":{},"chamber_cycle_down_to_lift_ms":{},"avg_chamber_cycle_ms":{},"poppet_lift_to_lift_interval_ms":{},"poppet_lift_pair":"{}","full_round_all_chambers_ms":{},"estimated_full_round_ms":{},"round_progress":"{}/{}","completed_rounds":{}}}"#,
            esc(&tm.active_group_key),
            opt_u64_json(tm.pulse_interval_ms),
            opt_u64_json(tm.avg_pulse_interval_ms()),
            opt_u64_json(tm.last_pulse_width_ms),
            opt_u64_json(tm.chamber_cycle_ms),
            opt_u64_json(tm.avg_chamber_cycle_ms()),
            opt_u64_json(tm.poppet_lift_interval_ms),
            esc(&tm.poppet_lift_pair),
            opt_u64_json(tm.full_round_cycle_ms),
            opt_u64_json(tm.estimated_full_round_ms()),
            tm.round_completed.len(),
            tm.total_chambers,
            tm.completed_rounds
        )
    };
    let timing_json = fmt_timing(&history.timing);
    let group_timings_json = history
        .group_timings
        .iter()
        .map(fmt_timing)
        .collect::<Vec<_>>()
        .join(",");

    let recent_frames = history
        .frames
        .iter()
        .rev()
        .take(60)
        .rev()
        .map(format_frame_compact)
        .collect::<Vec<_>>()
        .join(",");

    let recent_logs = history
        .logs
        .iter()
        .rev()
        .take(40)
        .rev()
        .map(|ev| {
            format!(
                r#"{{"ts":"{}","addr":"{}","msg":"{}"}}"#,
                esc(&ev.timestamp),
                esc(&ev.addr),
                esc(&ev.message)
            )
        })
        .collect::<Vec<_>>()
        .join(",");

    let raw_regs = history
        .latest()
        .or(probe_frame)
        .map(|f| {
            f.registers
                .iter()
                .map(|(k, v)| format!(r#""{}":{}"#, k, v))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();

    format!(
        r#"{{"tool":"PulseScope","conn_state":"{}","source":"{}","table":"{}","effective_points":{},"fc03_ranges":[{}],"timing_stats":{},"group_timings":[{}],"latest_registers":{{{}}},"recent_frames":[{}],"recent_logs":[{}]}}"#,
        conn_str,
        esc(&source_summary),
        esc(&table.source_name),
        table.effective_rows.len(),
        ranges,
        timing_json,
        group_timings_json,
        raw_regs,
        recent_frames,
        recent_logs
    )
}
