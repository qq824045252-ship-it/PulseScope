//! 启动期调试入口：允许通过 CLI 参数或环境变量自动导入点表、自动连接 TCP。
//!
//! 主要服务于自动化验证/无头调试，避免依赖 `rfd` 原生文件对话框：
//!
//! - `--import <xlsx>` 或 `PULSESCOPE_AUTO_IMPORT=<xlsx>`
//! - `--connect <host:port>` 或 `PULSESCOPE_AUTO_CONNECT=<host:port>`（也接受 `tcp://host:port`）
//! - `--poll-ms <ms>` 或 `PULSESCOPE_POLL_MS=<ms>`
//!
//! 命令行参数优先级高于环境变量；无效输入不会 panic，而是记录为警告交给 UI 展示。

use std::path::PathBuf;

pub const ENV_AUTO_IMPORT: &str = "PULSESCOPE_AUTO_IMPORT";
pub const ENV_AUTO_CONNECT: &str = "PULSESCOPE_AUTO_CONNECT";
pub const ENV_POLL_MS: &str = "PULSESCOPE_POLL_MS";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TcpTarget {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DebugEntry {
    pub import_excel: Option<PathBuf>,
    pub connect_tcp: Option<TcpTarget>,
    pub poll_ms: Option<u64>,
    /// 解析阶段的无效输入提示（不会阻止应用启动）
    pub warnings: Vec<String>,
}

impl DebugEntry {
    /// 从当前进程的 CLI 参数与环境变量构造（`--key=value` 与 `--key value` 均支持）。
    pub fn from_process() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        Self::parse(&args, |key| std::env::var(key).ok())
    }

    pub fn is_active(&self) -> bool {
        self.import_excel.is_some() || self.connect_tcp.is_some() || self.poll_ms.is_some()
    }

    pub fn parse<F>(args: &[String], env: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut entry = Self::default();

        // 1) 环境变量作为默认值
        if let Some(raw) = env(ENV_AUTO_IMPORT).filter(|s| !s.trim().is_empty()) {
            entry.import_excel = Some(PathBuf::from(expand_tilde(raw.trim())));
        }
        if let Some(raw) = env(ENV_AUTO_CONNECT).filter(|s| !s.trim().is_empty()) {
            match parse_tcp_target(raw.trim()) {
                Ok(target) => entry.connect_tcp = Some(target),
                Err(err) => entry
                    .warnings
                    .push(format!("{}={:?} 无效：{}", ENV_AUTO_CONNECT, raw, err)),
            }
        }
        if let Some(raw) = env(ENV_POLL_MS).filter(|s| !s.trim().is_empty()) {
            match parse_poll_ms(raw.trim()) {
                Ok(ms) => entry.poll_ms = Some(ms),
                Err(err) => entry
                    .warnings
                    .push(format!("{}={:?} 无效：{}", ENV_POLL_MS, raw, err)),
            }
        }

        // 2) 命令行参数覆盖环境变量
        let mut i = 0usize;
        while i < args.len() {
            let arg = &args[i];
            if let Some(raw) = take_opt_value(args, &mut i, "--import") {
                match raw {
                    Some(v) if !v.trim().is_empty() => {
                        entry.import_excel = Some(PathBuf::from(expand_tilde(v.trim())));
                    }
                    _ => entry.warnings.push("--import 缺少文件路径".to_string()),
                }
                continue;
            }
            if let Some(raw) = take_opt_value(args, &mut i, "--connect") {
                match raw {
                    Some(v) => match parse_tcp_target(v.trim()) {
                        Ok(target) => entry.connect_tcp = Some(target),
                        Err(err) => entry
                            .warnings
                            .push(format!("--connect {:?} 无效：{}", v, err)),
                    },
                    None => entry.warnings.push("--connect 缺少 host:port".to_string()),
                }
                continue;
            }
            if let Some(raw) = take_opt_value(args, &mut i, "--poll-ms") {
                match raw {
                    Some(v) => match parse_poll_ms(v.trim()) {
                        Ok(ms) => entry.poll_ms = Some(ms),
                        Err(err) => entry.warnings.push(format!("--poll-ms {:?} 无效：{}", v, err)),
                    },
                    None => entry.warnings.push("--poll-ms 缺少数值".to_string()),
                }
                continue;
            }
            // 未识别的参数直接忽略（避免与平台/GPUI 参数冲突）
            let _ = arg;
            i += 1;
        }

        entry
    }
}

/// 读取 `--name value` 或 `--name=value`；返回 `None` 表示当前参数不匹配。
///
/// 返回 `Some(None)` 表示匹配了开关但缺少值（`--import` 位于末尾或后面紧跟另一个 `--` 参数）。
fn take_opt_value(args: &[String], idx: &mut usize, name: &str) -> Option<Option<String>> {
    let arg = &args[*idx];
    if let Some(rest) = arg.strip_prefix(&format!("{name}=")) {
        *idx += 1;
        return Some(Some(rest.to_string()));
    }
    if arg == name {
        let next = args.get(*idx + 1);
        let has_value = next.is_some_and(|v| !v.starts_with("--"));
        if has_value {
            *idx += 2;
            Some(next.cloned())
        } else {
            *idx += 1;
            Some(None)
        }
    } else {
        None
    }
}

fn expand_tilde(raw: &str) -> String {
    if raw == "~" {
        return std::env::var("HOME").unwrap_or_else(|_| raw.to_string());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{}/{}", home.trim_end_matches('/'), rest);
        }
    }
    raw.to_string()
}

/// 解析 `host:port` / `tcp://host:port`（支持 `[::1]:5020` 形式）。
pub fn parse_tcp_target(raw: &str) -> Result<TcpTarget, String> {
    let s = raw.trim();
    let s = s
        .strip_prefix("tcp://")
        .or_else(|| s.strip_prefix("TCP://"))
        .unwrap_or(s);
    if s.is_empty() {
        return Err("缺少 host:port".to_string());
    }
    let (host_raw, port_raw) = s
        .rsplit_once(':')
        .ok_or_else(|| "格式应为 host:port（如 127.0.0.1:5020）".to_string())?;
    let host = host_raw.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() {
        return Err("host 不能为空".to_string());
    }
    let port: u16 = port_raw
        .trim()
        .parse()
        .map_err(|_| format!("端口无效: {}", port_raw))?;
    if port == 0 {
        return Err("端口必须在 1..=65535 范围内".to_string());
    }
    Ok(TcpTarget {
        host: host.to_string(),
        port,
    })
}

/// 解析轮询周期，并与 `connect_now` 的最小值 50ms 对齐。
pub fn parse_poll_ms(raw: &str) -> Result<u64, String> {
    let ms: u64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("轮询周期必须是非负整数: {}", raw))?;
    Ok(ms.max(50))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn test_env_auto_import_and_connect() {
        let entry = DebugEntry::parse(&[], |key| match key {
            ENV_AUTO_IMPORT => Some("examples/[IO]模板.xlsx".into()),
            ENV_AUTO_CONNECT => Some("127.0.0.1:5020".into()),
            ENV_POLL_MS => Some("300".into()),
            _ => None,
        });
        assert_eq!(
            entry.import_excel.as_deref(),
            Some(std::path::Path::new("examples/[IO]模板.xlsx"))
        );
        assert_eq!(
            entry.connect_tcp,
            Some(TcpTarget {
                host: "127.0.0.1".into(),
                port: 5020
            })
        );
        assert_eq!(entry.poll_ms, Some(300));
        assert!(entry.warnings.is_empty());
    }

    #[test]
    fn test_cli_overrides_env_and_supports_equals_form() {
        let entry = DebugEntry::parse(
            &args(&[
                "--import=cli.xlsx",
                "--connect",
                "tcp://10.0.0.8:1502",
                "--poll-ms=80",
                "--unknown-flag",
            ]),
            |key| match key {
                ENV_AUTO_IMPORT => Some("env.xlsx".into()),
                ENV_AUTO_CONNECT => Some("127.0.0.1:5020".into()),
                ENV_POLL_MS => Some("300".into()),
                _ => None,
            },
        );
        assert_eq!(entry.import_excel.as_deref(), Some(std::path::Path::new("cli.xlsx")));
        assert_eq!(
            entry.connect_tcp,
            Some(TcpTarget {
                host: "10.0.0.8".into(),
                port: 1502
            })
        );
        assert_eq!(entry.poll_ms, Some(80));
        assert!(entry.warnings.is_empty());
    }

    #[test]
    fn test_invalid_inputs_become_warnings_without_panic() {
        let entry = DebugEntry::parse(
            &args(&["--connect", "no-port", "--poll-ms", "abc", "--import"]),
            |key| match key {
                ENV_AUTO_CONNECT => Some(":5020".into()),
                _ => None,
            },
        );
        assert!(entry.import_excel.is_none());
        assert!(entry.connect_tcp.is_none());
        assert_eq!(entry.warnings.len(), 4, "warnings: {:?}", entry.warnings);
        assert!(!entry.is_active());
    }

    #[test]
    fn test_parse_tcp_target_variants() {
        assert_eq!(
            parse_tcp_target("127.0.0.1:5020").unwrap(),
            TcpTarget {
                host: "127.0.0.1".into(),
                port: 5020
            }
        );
        assert_eq!(
            parse_tcp_target(" tcp://127.0.0.1:5020 ").unwrap(),
            TcpTarget {
                host: "127.0.0.1".into(),
                port: 5020
            }
        );
        assert_eq!(
            parse_tcp_target("[::1]:5020").unwrap(),
            TcpTarget {
                host: "::1".into(),
                port: 5020
            }
        );
        assert!(parse_tcp_target("127.0.0.1:0").is_err());
        assert!(parse_tcp_target("127.0.0.1:70000").is_err());
        assert!(parse_tcp_target("127.0.0.1").is_err());
        assert!(parse_tcp_target(":5020").is_err());
    }

    #[test]
    fn test_poll_ms_clamps_to_50() {
        assert_eq!(parse_poll_ms("10").unwrap(), 50);
        assert_eq!(parse_poll_ms("200").unwrap(), 200);
        assert!(parse_poll_ms("-1").is_err());
        assert!(parse_poll_ms("").is_err());
    }

    #[test]
    fn test_default_entry_inactive() {
        let entry = DebugEntry::parse(&[], no_env);
        assert!(!entry.is_active());
        assert_eq!(entry, DebugEntry::default());
    }
}
