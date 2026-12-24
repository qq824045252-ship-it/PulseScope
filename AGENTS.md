# AGENTS.md — PulseScope

Pure Rust (`edition = "2024"`) + GPUI Kit (`gpui-kit` v1, `gpui-fast`) visual commissioning workbench for baghouse dust collector Modbus Holding Registers (TCP & RTU).

## Build, Test & Debug Entry

```bash
cargo test
cargo build
cargo run
```

Headless / scripted startup flags (CLI overrides env):
- `--import <xlsx>` / `PULSESCOPE_AUTO_IMPORT`: auto-import Excel point table on startup
- `--connect <host:port>` / `PULSESCOPE_AUTO_CONNECT`: auto-connect Modbus TCP (also accepts `tcp://host:port`)
- `--poll-ms <ms>` / `PULSESCOPE_POLL_MS`: polling interval (min `50` ms)
- Local diagnostic HTTP snapshot: `http://127.0.0.1:18088/snapshot` (`src/ai_bridge.rs`)

## Domain Invariants

1. **Universal Point Table = Address Dictionary Only**: `examples/[IO]模板.xlsx` is shared across online and offline collectors. Never infer or auto-switch online/offline mode from the point table; mode must always be explicitly chosen by the user.
2. **Concurrency Model (`单路 / 双路 / 多路`)**:
   - `1..=8` independent cleaning lanes (`GroupSpec`), each with its own mode (`Offline` / `Online`), `PoppetPolarity`, schematic, waveform tracks, `TimingStats` (`HistoryRing::group_timings`), and intra-lane mutual-exclusion checks.
   - Do not use "单列/双列" for logical cleaning queues.
3. **5 Signal Primitives**:
   - **提升阀动作 (`Bool`)**: single-bit or dual-bit (得电/失电), configurable polarity (`PoppetPolarity::EnergizeToClose` vs `EnergizeToOpen`).
   - **提升阀状态限位 (`Bool`, optional)**: 开到位/关到位; displayed side-by-side with action signal, alarming only when mismatch persists beyond `HistoryRing::mismatch_timeout_ms` (default `3000` ms).
   - **箱体号**: `Int` (common) or `Bool` bitmap.
   - **脉冲阀**: `Int`, `SharedBitmap` (common), or `MatrixBitmap` (independent valve bits).
   - **模拟量**: continuous Holding Register values (粉尘、静电、压力 1~4 等).
4. **Operating Modes**:
   - **离线 (`Offline`)**: requires poppet action (`Bool`) + optional status limits (`Bool`) + pulse (`Int`/`Bool`).
   - **在线 (`Online`)**: chamber ID (`Int`/`Bool`, optional only with `MatrixBitmap` pulse) + pulse (`Int`/`Bool`); suppresses offline poppet interlock alarms.

## Module Map

- `src/model.rs` — Core types (`BmsPointTable`, `GroupSpec`, `PoppetPolarity`, `DecodedFrame`, `SourceConfig`).
- `src/excel.rs` — BMS Excel parser (`parse_address_cell`, `parse_bms_matrix`), template exporter, and FC03 range coalescing (`coalesce_read_ranges`).
- `src/wizard.rs` — Unified 3-step configuration core (`WizardProfile`, `bitmap_at`, dictionary prefill & `from_point_table`, `to_point_table`, Save As `.xlsx` / zero-dep `.json`).
- `src/poller.rs` — Async Tokio Modbus TCP/RTU poller + gated FC06 live write.
- `src/modbus_sim.rs` — Zero-dep local Modbus TCP slave server exposing live `.psrec` playback registers (FC03/FC04 + silent FC06/FC16 ack) to external commissioning devices.
- `src/recorder.rs` — `.psrec` recording session (`RecWriter` streaming keyframe+delta JSONL, `RecSession` random-access replay, point-table snapshot persistence via serde).
- `src/decoder.rs` — Register-to-frame decoder (`decode_frame`, `preview_frame`), per-group polarity & multi-chamber fidelity.
- `src/history.rs` — Ring buffer, edge-triggered event log, per-group `TimingStats`, action/limit mismatch debounce, `fmt_duration_ms(Option<u64>)`.
- `src/ai_bridge.rs` — Local HTTP JSON snapshot server on `127.0.0.1:18088`.
- `src/debug_entry.rs` — CLI/env auto-import and auto-connect loader.
- `src/ui/` — GPUI views: `mod.rs` (app state, top bar, modals, keyboard), `wizard.rs` (3-step wizard modal), `schematic.rs` (instant schematic + per-lane timing), `waveform.rs` (multi-track GPUI canvas), `registers.rs` (ModScan table, logs, point-table drawer).

## Engineering & `gpui-kit` v1.1 Rules

- Keep dependencies minimal: `serde` / `serde_json` are approved solely for `.psrec` recording snapshot persistence; keep wizard/bridge JSON zero-dep.
- Import `use gpui_kit::base::StyledExt;` in every `src/ui/*.rs` file.
- Pass `cx` to `window.focus(&this.focus_handle, cx)`.
- Use explicit `.flex().flex_row()` instead of `.h_flex()` on main layout columns.
- Always assign `.id(...)` to `.overflow_y_scroll()` containers.
- `fmt_duration_ms` takes `Option<u64>` directly (do not wrap in `.map(fmt_duration_ms)`).
- Never claim `cargo test`/`cargo build` passed without running them; add regression unit tests for bug fixes and mode/decoder changes.
