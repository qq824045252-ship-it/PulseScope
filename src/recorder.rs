use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, FixedOffset, Local};
use serde::{Deserialize, Serialize};

use crate::model::{BmsPointTable, RegisterMap};

/// `.psrec` 录制文件格式版本号
pub const REC_VERSION: u32 = 1;
/// 每隔多少帧强制写入一个全量关键帧（便于随机 Seek 毫秒级还原）
pub const KEYFRAME_INTERVAL: usize = 50;

/// `.psrec` 第 1 行元数据头
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecHeader {
    pub v: u32,
    pub started_at: String,
    pub source: String,
    pub poll_ms: u64,
    #[serde(default = "default_mismatch_timeout_ms")]
    pub mismatch_timeout_ms: u64,
    #[serde(default)]
    pub baghouse_name: String,
    #[serde(default)]
    pub event_name: String,
    #[serde(default)]
    pub table: Option<BmsPointTable>,
}

fn default_mismatch_timeout_ms() -> u64 {
    3000
}

/// `.psrec` 第 2 行起的单帧 JSONL 结构（关键帧带 `k: 1` + `r`，增量帧带 `d`）
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecFrameLine {
    t: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    k: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r: Option<Vec<(u16, u16)>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    d: Option<Vec<(u16, u16)>>,
}

#[derive(Debug, Clone, Default)]
pub struct RecStats {
    pub frames: u64,
    pub duration_ms: u64,
    pub bytes: u64,
}

/// 流式 `.psrec` 写入器：每写一帧立即 `flush()`，防止现场异常断电/闪退丢失已录数据。
pub struct RecWriter {
    writer: BufWriter<File>,
    frame_count: u64,
    last_t_ms: u64,
    bytes_written: u64,
    last_regs: RegisterMap,
}

impl RecWriter {
    pub fn create(path: &Path, header: &RecHeader) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("无法创建录制目录: {}", parent.display())
                })?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("无法创建录制文件: {}", path.display()))?;
        let mut writer = BufWriter::new(file);
        let mut line = serde_json::to_string(header).context("序列化录制文件头失败")?;
        line.push('\n');
        writer
            .write_all(line.as_bytes())
            .with_context(|| format!("写入录制文件头失败: {}", path.display()))?;
        writer.flush().context("刷新录制文件头失败")?;
        Ok(Self {
            writer,
            frame_count: 0,
            last_t_ms: 0,
            bytes_written: line.len() as u64,
            last_regs: RegisterMap::new(),
        })
    }

    /// 写入一帧原始寄存器快照。
    ///
    /// 以下情况强制写全量关键帧 (`k: 1`)：
    /// 1. 首帧 (`frame_count == 0`)
    /// 2. 每满 `KEYFRAME_INTERVAL` (50) 帧
    /// 3. 调用方显式指定 `force_keyframe`（如断线重连后首帧）
    /// 4. 寄存器地址集合变化（防止中途切换点表或扫描范围时消失的地址残留在 `last_regs` 中）
    pub fn write_frame(
        &mut self,
        t_ms: u64,
        regs: &RegisterMap,
        force_keyframe: bool,
    ) -> Result<()> {
        let mono_t = t_ms.max(self.last_t_ms);
        let keyset_changed = self.frame_count > 0
            && (regs.len() != self.last_regs.len()
                || regs.keys().ne(self.last_regs.keys()));
        let is_keyframe = self.frame_count == 0
            || force_keyframe
            || keyset_changed
            || (self.frame_count as usize) % KEYFRAME_INTERVAL == 0;

        let record = if is_keyframe {
            RecFrameLine {
                t: mono_t,
                k: Some(1),
                r: Some(regs.iter().map(|(&a, &v)| (a, v)).collect()),
                d: None,
            }
        } else {
            let mut delta = Vec::new();
            for (&a, &v) in regs {
                if self.last_regs.get(&a).copied() != Some(v) {
                    delta.push((a, v));
                }
            }
            RecFrameLine {
                t: mono_t,
                k: None,
                r: None,
                d: Some(delta),
            }
        };

        let mut line = serde_json::to_string(&record).context("序列化录制帧失败")?;
        line.push('\n');
        self.writer.write_all(line.as_bytes()).context("写入录制帧失败")?;
        self.writer.flush().context("刷新录制帧失败")?;

        self.bytes_written += line.len() as u64;
        self.frame_count += 1;
        self.last_t_ms = mono_t;
        self.last_regs = regs.clone();
        Ok(())
    }

    pub fn stats(&self) -> RecStats {
        RecStats {
            frames: self.frame_count,
            duration_ms: self.last_t_ms,
            bytes: self.bytes_written,
        }
    }
}

#[derive(Debug, Clone)]
enum StoredFrameData {
    Keyframe(Vec<(u16, u16)>),
    Delta(Vec<(u16, u16)>),
}

#[derive(Debug, Clone)]
struct StoredFrame {
    t_ms: u64,
    data: StoredFrameData,
}

/// 内存回放会话：支持微秒级随机 Seek (`regs_at`) 与按时长回溯预热 (`window_by_duration`)。
#[derive(Debug, Clone)]
pub struct RecSession {
    pub header: RecHeader,
    started_at_parsed: Option<DateTime<FixedOffset>>,
    frames: Vec<StoredFrame>,
    /// 所有关键帧在 `frames` 中的下标（单调递增，用于二分查找）
    keyframe_indices: Vec<usize>,
}

impl RecSession {
    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("无法打开录制文件: {}", path.display()))?;
        let reader = BufReader::new(file);
        let mut lines: Vec<String> = Vec::new();
        for line_res in reader.lines() {
            let line = line_res.with_context(|| format!("读取录制文件失败: {}", path.display()))?;
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            bail!("录制文件为空: {}", path.display());
        }

        let header: RecHeader = serde_json::from_str(&lines[0])
            .with_context(|| format!("录制文件头解析失败: {}", path.display()))?;
        if header.v != REC_VERSION {
            bail!(
                "不支持的录制文件版本: v{}（当前仅支持 v{}）",
                header.v,
                REC_VERSION
            );
        }

        let mut frames = Vec::with_capacity(lines.len().saturating_sub(1));
        let mut keyframe_indices = Vec::new();
        let total_lines = lines.len();

        for (i, raw) in lines.iter().enumerate().skip(1) {
            let is_last_line = i + 1 == total_lines;
            let parsed: RecFrameLine = match serde_json::from_str(raw) {
                Ok(v) => v,
                Err(err) => {
                    // 末尾最后一行允许因异常退出被截断，静默忽略并保留前面全部完整帧
                    if is_last_line && !frames.is_empty() {
                        break;
                    }
                    bail!("录制文件第 {} 行损坏: {}", i + 1, err);
                }
            };

            let frame_idx = frames.len();
            if parsed.k == Some(1) {
                let Some(full) = parsed.r else {
                    bail!("录制文件第 {} 行关键帧缺少寄存器数组 r", i + 1);
                };
                keyframe_indices.push(frame_idx);
                frames.push(StoredFrame {
                    t_ms: parsed.t,
                    data: StoredFrameData::Keyframe(full),
                });
            } else {
                if frame_idx == 0 {
                    bail!("录制文件首帧必须为关键帧 (k: 1)");
                }
                let Some(delta) = parsed.d else {
                    bail!("录制文件第 {} 行增量帧缺少字段 d", i + 1);
                };
                frames.push(StoredFrame {
                    t_ms: parsed.t,
                    data: StoredFrameData::Delta(delta),
                });
            }
        }

        if frames.is_empty() {
            bail!("录制文件不包含任何有效采样帧");
        }

        let started_at_parsed = DateTime::parse_from_rfc3339(&header.started_at).ok();
        Ok(Self {
            header,
            started_at_parsed,
            frames,
            keyframe_indices,
        })
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn duration_ms(&self) -> u64 {
        self.frames.last().map(|f| f.t_ms).unwrap_or(0)
    }

    pub fn t_ms_at(&self, idx: usize) -> u64 {
        self.frames
            .get(idx.min(self.frames.len().saturating_sub(1)))
            .map(|f| f.t_ms)
            .unwrap_or(0)
    }

    /// 将第 `idx` 帧的时间格式化为录制时的绝对时钟 `HH:MM:SS.mmm`（若头时间不可解析则退化为相对时间）
    pub fn timestamp_at(&self, idx: usize) -> String {
        let t_ms = self.t_ms_at(idx);
        if let Some(start) = self.started_at_parsed {
            let dt = start + Duration::milliseconds(t_ms as i64);
            dt.format("%H:%M:%S%.3f").to_string()
        } else {
            format_rel_ms(t_ms)
        }
    }

    /// 二分定位 `<= idx` 最近关键帧并还原该帧完整寄存器表（关键帧整体替换 map，非 merge）。
    pub fn regs_at(&self, idx: usize) -> RegisterMap {
        if self.frames.is_empty() {
            return RegisterMap::new();
        }
        let target = idx.min(self.frames.len() - 1);
        let kf_pos = match self.keyframe_indices.binary_search(&target) {
            Ok(pos) => pos,
            Err(pos) => pos.saturating_sub(1),
        };
        let start = self.keyframe_indices[kf_pos];
        let mut map = RegisterMap::new();
        for f in &self.frames[start..=target] {
            apply_stored_frame(&mut map, f);
        }
        map
    }

    /// 从目标帧 `idx` 往前按录制时长 `lookback_ms` 回溯（受 `max_frames` 封顶），
    /// 返回按时间正序排列的 `(frame_idx, t_ms, RegisterMap)` 窗口，供 Seek 预热与片段导出使用。
    pub fn window_by_duration(
        &self,
        idx: usize,
        lookback_ms: u64,
        max_frames: usize,
    ) -> Vec<(usize, u64, RegisterMap)> {
        if self.frames.is_empty() || max_frames == 0 {
            return Vec::new();
        }
        let target = idx.min(self.frames.len() - 1);
        let target_t = self.frames[target].t_ms;
        let min_t = target_t.saturating_sub(lookback_ms);

        // 先按时长找到窗口起点，再用 max_frames 封顶
        let mut win_start = target;
        while win_start > 0 && self.frames[win_start - 1].t_ms >= min_t {
            win_start -= 1;
        }
        let cap_start = target.saturating_sub(max_frames.saturating_sub(1));
        win_start = win_start.max(cap_start);

        // 从 <= win_start 最近的关键帧开始顺推，O(window) 还原整个窗口
        let kf_pos = match self.keyframe_indices.binary_search(&win_start) {
            Ok(pos) => pos,
            Err(pos) => pos.saturating_sub(1),
        };
        let scan_start = self.keyframe_indices[kf_pos];

        let mut map = RegisterMap::new();
        let mut out = Vec::with_capacity(target - win_start + 1);
        for cur in scan_start..=target {
            let f = &self.frames[cur];
            apply_stored_frame(&mut map, f);
            if cur >= win_start {
                out.push((cur, f.t_ms, map.clone()));
            }
        }
        out
    }
}

fn apply_stored_frame(map: &mut RegisterMap, frame: &StoredFrame) {
    match &frame.data {
        StoredFrameData::Keyframe(full) => {
            map.clear();
            for &(a, v) in full {
                map.insert(a, v);
            }
        }
        StoredFrameData::Delta(delta) => {
            for &(a, v) in delta {
                map.insert(a, v);
            }
        }
    }
}

/// 计算回放相邻两帧之间的墙钟等待毫秒数：
/// - 正常帧间隔按 `dt_ms / speed` 缩放；
/// - 遇到长断线空档（`dt_ms > max(poll_ms * 2, 1000)`）时，等待上限压到 `1000ms`，避免回放干等；
///   时序统计使用真实 `sample_ms`，不受空档压缩影响。
pub fn playback_step_wait_ms(dt_ms: u64, poll_ms: u64, speed: f32) -> u64 {
    let gap_threshold = (poll_ms.saturating_mul(2)).max(1000);
    let spd = speed.clamp(0.1, 20.0);
    if dt_ms > gap_threshold {
        let compressed = (1000.0 / spd).round() as u64;
        compressed.clamp(50, 1000)
    } else {
        ((dt_ms as f32) / spd).round().max(10.0) as u64
    }
}

/// 格式化相对录制时长为 `MM:SS.d`（超 1 小时显示 `H:MM:SS`）
pub fn format_rel_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let tenths = (ms % 1000) / 100;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, mins, secs)
    } else {
        format!("{:02}:{:02}.{}", mins, secs, tenths)
    }
}

/// 格式化实际录制的寄存器段摘要（如 `40001..=40035 (35词)`），防止现场盲录
pub fn format_reg_range_label(regs: &RegisterMap) -> String {
    let Some(&first) = regs.keys().next() else {
        return "0词".to_string();
    };
    let last = *regs.keys().next_back().unwrap_or(&first);
    if first == last {
        format!("{} (1词)", first)
    } else {
        format!("{}..={} ({}词)", first, last, regs.len())
    }
}

/// 清洗除尘器项目目录名：保留中文、字母、数字与常见分隔符，移除路径非法字符。
pub fn sanitize_project_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "未命名除尘器".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 项目根目录：`~/Documents/PulseScope/`（兼容 Linux XDG 与 Windows USERPROFILE）
pub fn pulsescope_projects_root() -> PathBuf {
    resolve_documents_dir().join("PulseScope")
}

/// 指定除尘器项目目录：`~/Documents/PulseScope/<除尘器名称>/`
pub fn project_dir_for(baghouse_name: &str) -> PathBuf {
    pulsescope_projects_root().join(sanitize_project_name(baghouse_name))
}

/// 生成指定除尘器项目下的默认录制文件路径：`<项目目录>/recordings/ps_YYYYMMDD_HHMMSS.psrec`
pub fn default_recording_path_for(baghouse_name: &str) -> PathBuf {
    let dir = project_dir_for(baghouse_name).join("recordings");
    let fname = format!("ps_{}.psrec", Local::now().format("%Y%m%d_%H%M%S"));
    dir.join(fname)
}

/// 单个录制事件摘要（通过快速读取 `.psrec` 首尾行生成，供「回放」下拉面板零延迟展示）
#[derive(Debug, Clone)]
pub struct EventSummary {
    pub path: PathBuf,
    pub title: String,
    pub started_at: String,
    pub duration_ms: u64,
    pub frames: usize,
    pub source: String,
}

/// 单个除尘器项目摘要
#[derive(Debug, Clone)]
pub struct ProjectEntry {
    pub name: String,
    pub dir: PathBuf,
    pub has_table: bool,
    pub events: Vec<EventSummary>,
}

/// 扫描默认项目根目录下的全部除尘器项目与录制事件
pub fn scan_projects() -> Vec<ProjectEntry> {
    scan_projects_in(&pulsescope_projects_root())
}

/// 扫描指定根目录下的除尘器项目与录制事件（按录制时间倒序）
pub fn scan_projects_in(root: &Path) -> Vec<ProjectEntry> {
    let mut projects: Vec<ProjectEntry> = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return projects;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('.') {
            continue;
        }
        // 兼容旧版直接落在 PulseScope/recordings/ 下的散录文件
        if dir_name == "recordings" {
            let legacy_events = scan_recording_dir(&path);
            if !legacy_events.is_empty() {
                projects.push(ProjectEntry {
                    name: "历史散录".to_string(),
                    dir: path,
                    has_table: false,
                    events: legacy_events,
                });
            }
            continue;
        }
        let rec_dir = path.join("recordings");
        let events = scan_recording_dir(&rec_dir);
        let has_table = std::fs::read_dir(&path)
            .ok()
            .map(|it| {
                it.flatten().any(|f| {
                    f.path()
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("xlsx") || e.eq_ignore_ascii_case("json"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        projects.push(ProjectEntry {
            name: dir_name,
            dir: path,
            has_table,
            events,
        });
    }
    // 有最新事件的项目靠前，再按名称排序
    projects.sort_by(|a, b| {
        let a_ts = a.events.first().map(|e| e.started_at.as_str()).unwrap_or("");
        let b_ts = b.events.first().map(|e| e.started_at.as_str()).unwrap_or("");
        b_ts.cmp(a_ts).then_with(|| a.name.cmp(&b.name))
    });
    projects
}

fn scan_recording_dir(dir: &Path) -> Vec<EventSummary> {
    let mut events = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return events;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let is_psrec = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("psrec"))
            .unwrap_or(false);
        if !is_psrec {
            continue;
        }
        if let Some(ev) = summarize_psrec_file(&p) {
            events.push(ev);
        }
    }
    events.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| b.path.cmp(&a.path)));
    events
}

fn summarize_psrec_file(path: &Path) -> Option<EventSummary> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);
    let mut lines_iter = reader.lines();
    let first_line = lines_iter.next()?.ok()?;
    let header: RecHeader = serde_json::from_str(&first_line).ok()?;
    if header.v != REC_VERSION {
        return None;
    }
    let mut frames = 0usize;
    let mut last_non_empty: Option<String> = None;
    for line in lines_iter.flatten() {
        if !line.trim().is_empty() {
            frames += 1;
            last_non_empty = Some(line);
        }
    }
    let duration_ms = last_non_empty
        .as_deref()
        .and_then(|l| serde_json::from_str::<RecFrameLine>(l).ok())
        .map(|f| f.t)
        .unwrap_or(0);
    let started_short = DateTime::parse_from_rfc3339(&header.started_at)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|_| header.started_at.clone());
    let title = if !header.event_name.trim().is_empty() {
        header.event_name.trim().to_string()
    } else {
        format!("{} 录制", started_short)
    };
    Some(EventSummary {
        path: path.to_path_buf(),
        title,
        started_at: started_short,
        duration_ms,
        frames,
        source: header.source,
    })
}

/// 一键以除尘器名称建立项目目录并导出：点位表 `.xlsx`、向导配置 `.json`、AI 快照 `.json` 与已有 `.psrec` 录制文件。
pub fn export_project_bundle(
    baghouse_name: &str,
    table: &BmsPointTable,
    wizard_json: &str,
    ai_snapshot_json: &str,
    target_parent: &Path,
) -> Result<PathBuf> {
    let safe = sanitize_project_name(baghouse_name);
    let out_dir = target_parent.join(&safe);
    let rec_out = out_dir.join("recordings");
    let snap_out = out_dir.join("snapshots");
    std::fs::create_dir_all(&rec_out)
        .with_context(|| format!("无法创建项目录制目录: {}", rec_out.display()))?;
    std::fs::create_dir_all(&snap_out)
        .with_context(|| format!("无法创建项目快照目录: {}", snap_out.display()))?;

    if !table.is_empty() {
        let xlsx_path = out_dir.join(format!("{}_点位表.xlsx", safe));
        crate::excel::export_bms_template_xlsx(table, &xlsx_path)?;
    }

    let cfg_path = out_dir.join(format!("{}_配置.json", safe));
    std::fs::write(&cfg_path, wizard_json)
        .with_context(|| format!("写入向导配置失败: {}", cfg_path.display()))?;

    let snap_name = format!(
        "ai_snapshot_{}.json",
        Local::now().format("%Y%m%d_%H%M%S")
    );
    let snap_path = snap_out.join(snap_name);
    std::fs::write(&snap_path, ai_snapshot_json)
        .with_context(|| format!("写入 AI 诊断快照失败: {}", snap_path.display()))?;

    // 若导出目标不是当前默认项目目录，则把默认项目下已有录制一并复制过来
    let default_rec_dir = project_dir_for(baghouse_name).join("recordings");
    if default_rec_dir != rec_out && default_rec_dir.is_dir() {
        if let Ok(rd) = std::fs::read_dir(&default_rec_dir) {
            for entry in rd.flatten() {
                let src = entry.path();
                if src.is_file()
                    && src
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("psrec"))
                        .unwrap_or(false)
                {
                    if let Some(fname) = src.file_name() {
                        let _ = std::fs::copy(&src, rec_out.join(fname));
                    }
                }
            }
        }
    }

    Ok(out_dir)
}

fn resolve_documents_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DOCUMENTS_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home_path = PathBuf::from(&home);
        // 兼容 Linux user-dirs.dirs 配置
        let user_dirs = home_path.join(".config").join("user-dirs.dirs");
        if let Ok(text) = std::fs::read_to_string(&user_dirs) {
            for line in text.lines() {
                let line = line.trim();
                if let Some(rest) = line.strip_prefix("XDG_DOCUMENTS_DIR=") {
                    let unquoted = rest.trim().trim_matches('"');
                    if let Some(sub) = unquoted.strip_prefix("$HOME/") {
                        return home_path.join(sub);
                    } else if !unquoted.is_empty() {
                        return PathBuf::from(unquoted);
                    }
                }
            }
        }
        return home_path.join("Documents");
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("Documents");
        }
    }
    PathBuf::from(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::excel::parse_bms_matrix;
    use crate::model::{BitBinding, ChamberSource, GroupOption, GroupSpec, PoppetPolarity, PulseSource, ViewSpec};
    use std::collections::BTreeMap;

    fn temp_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("pulsescope_test_{}_{}.psrec", std::process::id(), name));
        p
    }

    fn sample_header(table: Option<BmsPointTable>) -> RecHeader {
        RecHeader {
            v: REC_VERSION,
            started_at: "2026-12-24T14:30:00+08:00".into(),
            source: "TCP 127.0.0.1:5020 [ID=1] 200ms".into(),
            poll_ms: 200,
            mismatch_timeout_ms: 3000,
            baghouse_name: "3号高炉出铁场除尘器".into(),
            event_name: String::new(),
            table,
        }
    }

    #[test]
    fn test_roundtrip_keyframe_delta_and_regs_at() {
        let path = temp_path("roundtrip");
        let mut writer = RecWriter::create(&path, &sample_header(None)).unwrap();

        let mut expected: Vec<RegisterMap> = Vec::new();
        for i in 0..120u64 {
            let mut regs = RegisterMap::new();
            regs.insert(40001, (100 + i) as u16);
            regs.insert(40002, (i % 7) as u16);
            regs.insert(40020, if i % 10 < 5 { 1 } else { 0 });
            writer.write_frame(i * 200, &regs, false).unwrap();
            expected.push(regs);
        }
        assert_eq!(writer.stats().frames, 120);
        assert_eq!(writer.stats().duration_ms, 119 * 200);

        let session = RecSession::load(&path).unwrap();
        assert_eq!(session.len(), 120);
        assert_eq!(session.duration_ms(), 119 * 200);
        // 关键帧应在 0, 50, 100
        assert_eq!(session.keyframe_indices, vec![0, 50, 100]);
        for (idx, exp) in expected.iter().enumerate() {
            assert_eq!(&session.regs_at(idx), exp, "frame {} mismatch", idx);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_point_table_snapshot_roundtrip_including_matrix_bitmap() {
        let path = temp_path("table_snapshot");
        let rows = vec![
            vec!["除尘器运行状态".into(), "Bool".into(), "40007:0".into(), "".into()],
            vec!["粉尘".into(), "Int".into(), "40001".into(), "".into()],
            vec!["提升阀1得电".into(), "Bool".into(), "40020:0".into(), "".into()],
            vec!["提升阀1失电".into(), "Bool".into(), "40021:0".into(), "".into()],
        ];
        let mut table = parse_bms_matrix(&rows, "field_matrix.xlsx".into()).unwrap();
        // 注入一个 MatrixBitmap 分组，验证 tuple key (u16, u16) 的自定义 serde 往返
        let mut mat = BTreeMap::new();
        mat.insert(
            (1, 2),
            BitBinding {
                addr: 40030,
                bit: 3,
                polarity_high: true,
                desc: "1#箱 V2".into(),
            },
        );
        let mat_group = GroupSpec {
            name: "矩阵路".into(),
            chamber_count: 2,
            valve_count: 3,
            poppet_polarity: PoppetPolarity::EnergizeToOpen,
            mismatch_timeout_ms: 4500,
            chamber_source: ChamberSource::OnlineBitmap(BTreeMap::new()),
            pulse_source: PulseSource::MatrixBitmap(mat),
        };
        table.group_options.push(GroupOption {
            key: "mat-1".into(),
            group: mat_group.clone(),
        });
        table.views.push(ViewSpec {
            id: "v-mat".into(),
            label: "矩阵视图".into(),
            groups: vec![mat_group],
        });
        table.enabled_groups.insert("mat-1".into());

        let mut writer = RecWriter::create(&path, &sample_header(Some(table.clone()))).unwrap();
        let mut regs = RegisterMap::new();
        regs.insert(40001, 42);
        writer.write_frame(0, &regs, false).unwrap();

        let session = RecSession::load(&path).unwrap();
        let loaded = session.header.table.expect("应还原完整点表快照");
        assert_eq!(loaded.source_name, "field_matrix.xlsx");
        assert_eq!(loaded.status_bits.len(), 1);
        assert_eq!(loaded.status_bits[0].addr, 40007);
        assert!(loaded.enabled_groups.contains("mat-1"));
        let last_view = loaded.views.last().unwrap();
        match &last_view.groups[0].pulse_source {
            PulseSource::MatrixBitmap(m) => {
                assert_eq!(m.get(&(1, 2)).map(|b| (b.addr, b.bit)), Some((40030, 3)));
            }
            other => panic!("expected MatrixBitmap, got {:?}", other),
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_keyset_change_forces_keyframe_no_stale_keys() {
        let path = temp_path("keyset_change");
        let mut writer = RecWriter::create(&path, &sample_header(None)).unwrap();

        let mut r0 = RegisterMap::new();
        r0.insert(40001, 10);
        r0.insert(40002, 20);
        writer.write_frame(0, &r0, false).unwrap();

        // 第 1 帧移除 40002、新增 40005：必须强制写关键帧，回放时 40002 不应残留
        let mut r1 = RegisterMap::new();
        r1.insert(40001, 10);
        r1.insert(40005, 50);
        writer.write_frame(200, &r1, false).unwrap();

        let session = RecSession::load(&path).unwrap();
        assert_eq!(session.keyframe_indices, vec![0, 1]);
        assert_eq!(session.regs_at(0), r0);
        assert_eq!(session.regs_at(1), r1);
        assert!(!session.regs_at(1).contains_key(&40002));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_truncated_tail_line_ignored_and_corrupt_middle_errors() {
        let path = temp_path("truncated_tail");
        let mut writer = RecWriter::create(&path, &sample_header(None)).unwrap();
        let mut r0 = RegisterMap::new();
        r0.insert(40001, 7);
        writer.write_frame(0, &r0, false).unwrap();
        r0.insert(40001, 8);
        writer.write_frame(200, &r0, false).unwrap();
        drop(writer);

        // 模拟异常断电导致的尾部半截行
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(br#"{"t":400,"d":[[40001,"#).unwrap();
        }
        let session = RecSession::load(&path).unwrap();
        assert_eq!(session.len(), 2, "尾部截断行应被静默忽略");

        // 中间行损坏必须报错
        let bad_path = temp_path("corrupt_middle");
        std::fs::write(
            &bad_path,
            concat!(
                r#"{"v":1,"started_at":"2026-12-24T14:30:00+08:00","source":"test","poll_ms":200,"mismatch_timeout_ms":3000,"table":null}"#, "\n",
                r#"{"t":0,"k":1,"r":[[40001,1]]}"#, "\n",
                r#"{"t":200,BROKEN"#, "\n",
                r#"{"t":400,"d":[[40001,2]]}"#, "\n",
            ),
        )
        .unwrap();
        assert!(RecSession::load(&bad_path).is_err());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&bad_path);
    }

    #[test]
    fn test_version_mismatch_and_non_keyframe_first_line_error() {
        let p_ver = temp_path("bad_ver");
        std::fs::write(
            &p_ver,
            concat!(
                r#"{"v":99,"started_at":"2026-12-24T14:30:00+08:00","source":"test","poll_ms":200,"mismatch_timeout_ms":3000,"table":null}"#, "\n",
                r#"{"t":0,"k":1,"r":[[40001,1]]}"#, "\n",
            ),
        )
        .unwrap();
        assert!(RecSession::load(&p_ver).is_err());

        let p_first = temp_path("bad_first");
        std::fs::write(
            &p_first,
            concat!(
                r#"{"v":1,"started_at":"2026-12-24T14:30:00+08:00","source":"test","poll_ms":200,"mismatch_timeout_ms":3000,"table":null}"#, "\n",
                r#"{"t":0,"d":[[40001,1]]}"#, "\n",
            ),
        )
        .unwrap();
        assert!(RecSession::load(&p_first).is_err());

        let _ = std::fs::remove_file(&p_ver);
        let _ = std::fs::remove_file(&p_first);
    }

    #[test]
    fn test_window_by_duration_and_gap_compression() {
        let path = temp_path("window_duration");
        let mut writer = RecWriter::create(&path, &sample_header(None)).unwrap();
        for i in 0..100u64 {
            let mut r = RegisterMap::new();
            r.insert(40001, i as u16);
            writer.write_frame(i * 1000, &r, false).unwrap();
        }
        let session = RecSession::load(&path).unwrap();

        // 在第 90 秒处回溯 10 秒：应拿到 80..=90 共 11 帧
        let win = session.window_by_duration(90, 10_000, 600);
        assert_eq!(win.len(), 11);
        assert_eq!(win.first().unwrap().0, 80);
        assert_eq!(win.last().unwrap().0, 90);
        assert_eq!(win.last().unwrap().2.get(&40001), Some(&90));

        // 受 max_frames 封顶
        let capped = session.window_by_duration(90, 60_000, 5);
        assert_eq!(capped.len(), 5);
        assert_eq!(capped.first().unwrap().0, 86);
        assert_eq!(capped.last().unwrap().0, 90);

        // 正常间隔按倍速缩放，长断线空档压缩到 <= 1000ms
        assert_eq!(playback_step_wait_ms(200, 200, 1.0), 200);
        assert_eq!(playback_step_wait_ms(200, 200, 2.0), 100);
        assert_eq!(playback_step_wait_ms(200, 200, 0.5), 400);
        assert_eq!(playback_step_wait_ms(300_000, 200, 1.0), 1000);
        assert_eq!(playback_step_wait_ms(300_000, 200, 2.0), 500);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_sanitize_project_name_and_scan_projects_in() {
        assert_eq!(sanitize_project_name(" 3#高炉/除尘器:A "), "3#高炉_除尘器_A");
        assert_eq!(sanitize_project_name("   "), "未命名除尘器");

        let root = std::env::temp_dir().join(format!("pulsescope_proj_scan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let p_dir = root.join("3号高炉除尘器").join("recordings");
        std::fs::create_dir_all(&p_dir).unwrap();
        let f1 = p_dir.join("ps_20261224_100000.psrec");
        let f2 = p_dir.join("ps_20261224_160000.psrec");
        let mut h1 = sample_header(None);
        h1.started_at = "2026-12-24T10:00:00+08:00".into();
        let mut h2 = sample_header(None);
        h2.started_at = "2026-12-24T16:00:00+08:00".into();
        h2.event_name = "3#箱卡滞复现".into();

        let mut w1 = RecWriter::create(&f1, &h1).unwrap();
        let mut r = RegisterMap::new();
        r.insert(40020, 1);
        w1.write_frame(1200, &r, true).unwrap();
        let mut w2 = RecWriter::create(&f2, &h2).unwrap();
        w2.write_frame(3400, &r, true).unwrap();

        let list = scan_projects_in(&root);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "3号高炉除尘器");
        assert_eq!(list[0].events.len(), 2);
        assert_eq!(list[0].events[0].title, "3#箱卡滞复现");
        assert_eq!(list[0].events[0].duration_ms, 3400);
        assert_eq!(list[0].events[1].duration_ms, 1200);

        let export_parent = root.join("exports");
        let exported = export_project_bundle(
            "3号高炉除尘器",
            &BmsPointTable::default(),
            r#"{"version":1}"#,
            r#"{"ok":true}"#,
            &export_parent,
        )
        .unwrap();
        assert!(exported.join("3号高炉除尘器_配置.json").exists());
        assert!(exported.join("snapshots").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
