# Performance Strategy, Targets, Baselines & Regression Thresholds

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*  
**Rule:** Never fabricate benchmark or telemetry numbers. Never treat aspirational targets as absolute pass/fail gates across different hardware, OSes, compositors, or graphics backends.

---

## 1. Measurement Framework: Target vs Baseline vs Regression Threshold

Performance validation explicitly separates three concepts:
1. **Target (Aspirational Goal):** Directional engineering goal guiding architecture decisions—NOT an absolute pass/fail wall on arbitrary hardware.
2. **Baseline (Measured Fact):** Actual numbers captured on a clearly specified reference machine (OS, compositor, graphics backend, resolution/DPI, dataset size, release profile).
3. **Regression Threshold (Release Gate):** Maximum allowed degradation relative to the previously recorded baseline on the *same* reference host and scenario.

---

## 2. Reference Development Host

Captured directly on the target development host (`2026-11-29`):

| Component | Observed Hardware / Environment | Relevance |
|---|---|---|
| **OS / Kernel** | Linux `7.2.15-4-omarchy` (`x86_64`) | Primary Linux desktop target (Wayland / Hyprland) |
| **CPU** | Intel Core i7-8700K @ 3.70 GHz (6 cores / 12 threads) | Desktop reference CPU |
| **RAM** | 16 GiB (`15 GiB` usable) | Low app RSS matters when local LLMs share host memory |
| **GPU** | AMD Radeon RX 7600 (Navi 33 / RDNA3) | Supports `vulkan` and `rocm` `llama.cpp` backends via Lemonade |
| **Toolchain** | Dev host: `rustc 1.98.1` / `cargo 1.98.1` (MSRV: `1.95.0`; newer stable releases such as `1.100.1` exist) | Rust 2024 edition |

Every baseline entry MUST record: commit SHA, build profile (`--release`), display server/compositor (e.g., Wayland/Hyprland), `eframe` graphics backend (`glow`/OpenGL or `wgpu`), monitor scale factor, and fixture size.

---

## 3. Defined Benchmark Scenarios, Targets & Regression Thresholds

| Metric | Fixed Scenario / Dataset | Engineering Target | Regression Threshold (vs Baseline) | Measurement Method | First Measured |
|---|---|---|---|---|---|
| **Cold startup** | Clean process launch → first painted frame (cold OS page cache, empty or 50-thread DB) | `< 350 ms` | `≤ +15%` (or `+30 ms`, whichever is larger) | `--measure-startup` `Instant` delta (`main()` → first `update()` paint), median of 5 runs | M1 |
| **Warm startup** | Same scenario with warm OS page cache | `< 150 ms` | `≤ +15%` (or `+20 ms`) | Same instrumentation, median of 5 runs | M1 |
| **Idle CPU usage** | Window visible, 0 active streams, Hardware tab closed, after 30 s stabilization | `< 0.5%` | `≤ +0.5 percentage points` | `pidstat -p <pid> 1 30` (30 s average) | M1 |
| **Idle RSS (post-stabilization)** | Window open with 50 stored conversations, 60 s after launch | `< 80 MiB` | `≤ +20 MiB` (or `+20%`) | `/proc/<pid>/status` (`VmRSS` + `RssAnon`) after 60 s idle | M1 / M3 |
| **UI frame latency (streaming)** | Synthetic & live Lemonade stream at 80+ tok/s on fixed conversation sizes (**10 / 100 / 500 / 1,000 messages**, 50% Markdown + code blocks) | `p95 < 8 ms`, `p99 < 16 ms` | `p99 ≤ +20%` (or `+3 ms`) | Built-in frame-time ring buffer around `update()` exported via dev diagnostic flag | M3 / M6 |
| **Stream event → paint latency** | Time from SSE delta receipt in `kestrel-providers` to UI paint completion | `< 25 ms` | `≤ +10 ms` | `tracing` timestamp delta across coalescer + repaint | M2 / M3 |
| **Conversation load time** | Opening conversations of **100 / 500 / 1,000 messages** (50% Markdown/code) | `< 40 ms` (500 msgs) | `≤ +20%` | Timer from `LoadConversation` command to `ConversationLoaded` + first paint | M3 / M6 |
| **FTS5 search latency** | Seeded SQLite DB with **10,000 messages** | `< 20 ms` | `≤ +25%` | `criterion` micro-benchmark on `kestrel-storage` | M1 / M6 |

---

## 4. Profiling & Wayland Verification Guardrails

1. **Profile before optimizing:** Use `cargo flamegraph` / `perf` (Linux) and `tracing` spans to locate real hotspots before adding micro-optimizations.
2. **Micro-benchmarks (`criterion`):**
   - `kestrel-storage`: conversation list query, 100/500/1,000-message active-branch load, FTS5 `MATCH` query, 2 s / 2 KiB streaming checkpoint update.
   - `kestrel-providers`: SSE chunk parser throughput across fragmented TCP frames.
   - `kestrel-ui`: incremental Markdown block cache hit vs active-tail delta update cost.
3. **Linux/Wayland compatibility verification (mandatory alongside benchmarks in M1/M3/M6):**
   - Fractional scaling (e.g., 1.25× / 1.5×) text crispness & pointer coordinates.
   - Smooth interactive window resizing without black flicker or deadlocks.
   - Native Wayland clipboard copy/paste (messages, code blocks, composer input).
   - IME composition (`Enter` must not send mid-composition).
   - Keyboard shortcuts (`Ctrl+N`, `Ctrl+K`, `Ctrl+B`, `Ctrl+,`, `Esc`) and AccessKit focus tree.

---

## 5. Recorded Baselines Log

*No release binary exists yet (M0). Populate with exact commit SHA, date, environment/compositor/backend, dataset size, and raw measurements starting in M1.*

| Date | Milestone | Commit | Env (OS / Compositor / Backend / Scale) | Cold Start (ms) | Warm Start (ms) | Idle CPU (%) | Idle RSS (MiB) | Stream p99 @ 500m (ms) | Load 500m (ms) |
|---|---|---|---|---|---|---|---|---|---|
| *TBD* | M1 | — | Linux / Hyprland / TBD / 1.0× | *Not measured* | *Not measured* | *Not measured* | *Not measured* | N/A | N/A |
| *TBD* | M3 | — | Linux / Hyprland / TBD / 1.0× | *Not measured* | *Not measured* | *Not measured* | *Not measured* | *Not measured* | *Not measured* |
| *TBD* | M6 | — | Linux / Hyprland / TBD / 1.0× | *Not measured* | *Not measured* | *Not measured* | *Not measured* | *Not measured* | *Not measured* |
