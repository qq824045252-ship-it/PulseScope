# PulseScope

布袋除尘器 Modbus Holding Register 可视化调试台（**Rust + GPUI Kit (`gpui-fast`)**）。

## 功能清单
- **纯瞬时状态示意图**：提升阀得/失电（或上/下限位、动作命令）与脉冲阀即时通断，喷吹结束立即归零；12 箱自动卡片排布，24 箱（左/右岸）自动切换紧凑箱体条 + 共用脉冲阀条。
- **同步多轨时序波形（GPUI `canvas`）**：同时间轴绘制 `粉尘(40001)`、`压力1(40003)` 连续模拟量曲线 + 全分组（A/B 双列、左/右岸）提升阀得/失电、箱体号阶梯与脉冲阀柱状阶梯；时间轴窗口拍数**可点击直接输入任意正整数**（不限制固定档位，按输入自动扩容历史缓存）、清空波形与鼠标悬停采样点十字线检视。
- **ModScan 原始寄存器对照**：实时显示 `Addr / Label / DEC / HEX / 16-bit` 位条，寄存器值变化行自动高亮；联机 PLC 默认只读，可显式解锁 FC06 写入调试（点 Bit / 改 DEC）。
- **过程变化流水**：边沿触发记录提升阀切换、脉冲喷吹与异常告警，支持 `全部 / 仅提升阀 / 仅异常` 过滤与一键清空。
- **完整通讯配置面板**：支持 `Modbus TCP`（IP / Port / Slave ID / 轮询周期 / 超时）、`Modbus RTU`（自动枚举本机串口 / 波特率 / 数据位 / 校验位 / 停止位 / Slave ID / 轮询周期）。
- **原生 Excel 点表导入导出 + 点表管理视图**：直接导入 `[IO]模板.xlsx`（`BMS 通讯地址表`，兼容中英文冒号 `:` / `：` 与空类型列，自动过滤「备用」与「设定」行）或 8 列标准点表；支持一键导出 `.xlsx` 模板，并可在「点表管理」页面查看所有有效点位与合并后的 FC03 批量读段。
- **先连接设备，再选配置方式**：连接不再要求先导入点表；连接后可随时导入 Excel 点表，或直接在右侧诊断抽屉的「点表 → 公共配置」页签内填写同一套公共配置项生成点表（抽屉内切换「Excel 点位 / 公共配置」，不弹窗）。导入 Excel 后会自动回填到公共配置里方便修改；抽屉顶部固定显示导出标准模板 / 导入 Excel 两个图标按钮（带悬停提示）。两条路径共用同一套配置项结构（`point_config.rs`）与动态视图构建逻辑。导入点表或应用公共配置后，识别出的全部分组、线圈信号与模拟量**默认全部启用**；现场不用的分组可到「诊断抽屉 → 点表」中关闭，关闭后不参与监控与波形。手动配置默认是一份不含任何地址/数量的空白骨架，未填写任何有效点位时不会应用、更不会凭空生成默认 12 箱/24 箱等视图。

## 快速运行

```bash
cargo test
cargo run
```

## 调试入口（自动导入点表 / 自动连接）

用于脚本化验证或跳过 `rfd` 文件对话框，支持命令行参数（优先生效）与环境变量：

```bash
# 环境变量
PULSESCOPE_AUTO_IMPORT='examples/[IO]模板.xlsx' \
PULSESCOPE_AUTO_CONNECT=127.0.0.1:5020 \
PULSESCOPE_POLL_MS=200 \
cargo run

# 或 CLI 参数（支持 --key=value 与 --key value）
cargo run -- --import 'examples/[IO]模板.xlsx' --connect 127.0.0.1:5020 --poll-ms 200
```

- `--import <xlsx>` / `PULSESCOPE_AUTO_IMPORT`：启动时自动导入 Excel 点表并全部启用分组
- `--connect <host:port>` / `PULSESCOPE_AUTO_CONNECT`：自动连接 Modbus TCP（也接受 `tcp://host:port`）
- `--poll-ms <ms>` / `PULSESCOPE_POLL_MS`：轮询周期，最小 50ms

无效参数只产生警告（stderr 与控制台流水），不会阻止应用启动；不提供任何参数时行为与原先一致。

## 开源许可

本项目以 [MIT License](LICENSE) 开源，欢迎提交 Issue 与 Pull Request。

## 贡献

1. Fork 本仓库并创建特性分支
2. 运行 `cargo test` 确保全部测试通过
3. 提交 Pull Request 到 `main` 分支
