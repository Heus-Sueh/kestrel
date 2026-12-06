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

*Initial M1 cold-launch timing was captured live on Hyprland/Wayland (`ef520bf`); warm median, idle CPU, and idle RSS remain pending multi-run host capture.*

| Date | Milestone | Commit | Env (OS / Compositor / Backend / Scale) | Cold Start (ms) | Warm Start (ms) | Idle CPU (%) | Idle RSS (MiB) | Stream p99 @ 500m (ms) | Load 500m (ms) |
|---|---|---|---|---|---|---|---|---|---|
| 2026-11-29 | M1 | `ef520bf` | Linux 7.2.15-4-omarchy / Hyprland (Wayland) / `glow` / `x86_64` | `501.14` *(single cold run, first DB creation)* | *Pending 5-run median* | *Pending `pidstat`* | *Pending `VmRSS`* | N/A | N/A |
| 2026-12-03 | M3 | `feat/m3-functional-chat` *(headless `--release`)* | Linux 7.2.15-4-omarchy / headless `egui` + `SqliteStore` / `x86_64` (`rustc 1.98.1`) | *Pending live Wayland* | *Pending live Wayland* | *Pending `pidstat`* | *Pending `VmRSS`* | `9.17` *(headless synthetic; p50 `5.67`)* | `1.14` *(500 msgs SQLite)* |
| 2026-12-06 | M6 | `feat/m6-ux-virtualization-search-branching` *(headless `--release`)* | Linux 7.3.6-11-omarchy / headless `egui 0.37` + `SqliteStore` / `x86_64` (`rustc 1.98.1`) | *Pending live Wayland* | *Pending live Wayland* | *Pending `pidstat`* | *Pending `VmRSS`* | `0.52` *(virtualized 8/500 rows; 1,000m p99 `0.61`)* | `1.51` *(500m + siblings; 1,000m `3.01`)* |

### M1 Build & Live Host Observation Notes (`ef520bf`)

- **Live Hyprland/Wayland smoke run (`./target/release/kestrel-desktop --measure-startup`):**
  - Resolved XDG paths (`data_dir=/home/heus/.local/share/kestrel`, `settings_path=/home/heus/.config/kestrel/settings.toml`), painted first frame in **`501.14 ms`** (single cold launch including initial SQLite WAL + FTS5 DB creation and `glow`/Wayland surface init), and exited cleanly (`kestrel-desktop shut down cleanly`).
  - *Observation:* `501.14 ms` is a single cold first-run measurement (above the `< 350 ms` aspirational target; warm median + GL/font init profiling remain pending).
- **Release binary (`cargo build --release -p kestrel-desktop --offline`):** `target/release/kestrel-desktop`, `24,504,536 bytes` (`23.37 MiB`), built with `rustc 1.98.1` (`48a229cea 2026-09-01`).
- **Automated suite verified (`cargo test --workspace --offline`):** 62 passing tests (17 `kestrel-core`, 13 `kestrel-desktop`, 9 `kestrel-providers`, 12 `kestrel-storage`, 11 `kestrel-ui`), including runtime FTS5 `MATCH` with colon/URL queries, SQLite `busy_timeout` before WAL + clean checkpoint shutdown (including bounded best-effort checkpoint on stalled `AppCore` timeout), `StrictSecretStore` debug redaction, endpoint userinfo/query redaction and query/fragment rejection, atomic `settings.toml` persistence without clobbering corrupt/unsupported configs, default Lemonade idempotent seeding, scrollable `320x240` @ `1.40x` workspace layout with zero idle repaints, and UI `AppCore` event/delta ordering.

### Commands to Capture Live M1 Desktop Baseline (Run on Host Wayland Session)

```bash
# 1. Build release binary (if not already built)
cargo build --release -p kestrel-desktop

# 2. Startup timing (5 runs into an isolated temp dir; inspect "first frame painted" elapsed_ms)
#    Close the window manually on one run to verify clean on_exit persistence & exit code 0.
tmp_dir=$(mktemp -d)
for i in 1 2 3 4 5; do
  ./target/release/kestrel-desktop --data-dir "$tmp_dir" --measure-startup &
  pid=$!
  sleep 2
  kill -INT "$pid" 2>/dev/null || true
  wait "$pid" || true
done

# 3. Idle CPU (30 s average after stabilization) & Idle RSS (after 60 s open)
./target/release/kestrel-desktop --data-dir "$tmp_dir" --measure-startup &
pid=$!
sleep 30 && pidstat -p "$pid" 1 30
sleep 30 && grep -E '^(VmRSS|RssAnon):' "/proc/$pid/status"
```

*Also verify manually on Hyprland/Wayland: theme/window-size persistence across restart, fractional scaling (`1.25×` / `1.5×`), smooth resize, clipboard copy/paste, and `Ctrl+B` / `Ctrl+,` / `Esc` shortcuts + `xdg-open` via "Open Data Folder".*

---

### M3 Headless `--release` Synthetic Baseline (`2026-12-03`, Intel i7-8700K, `rustc 1.98.1`)

Measured via:
```bash
cargo test --release -p kestrel-desktop --test m3_end_to_end e2e_synthetic_m3_load_and_streaming_frame_metrics -- --nocapture
```

Dataset: real on-disk WAL `SqliteStore` + `MarkdownBlockCache` (`pulldown-cmark` + `syntect` `default-fancy`) + `render_shell_with_cache` (`1200×800`), 50% Markdown + Rust fenced code blocks, 20 streamed token deltas after historical cache warmup:

| Conversation Size | SQLite Active-Branch Load (ms) | Stream Frame p50 (ms) | Stream Frame p95 (ms) | Stream Frame p99 (ms) |
|---|---:|---:|---:|---:|
| **10 messages** | `0.16` | `0.25` | `2.57` | `2.57` |
| **100 messages** | `0.37` | `1.22` | `2.95` | `2.95` |
| **500 messages** | `1.14` | `5.67` | `9.17` | `9.17` |

*Note:* Headless `egui` measurements exclude GPU swapchain/compositor present time (`glow`/Wayland) and predate M6 `VirtualMessageList`. Live Hyprland/Wayland frame-time and idle RSS capture must still be run on the host session before formal M3 sign-off.

### Commands to Capture Live M3 Desktop Baseline (Run on Host Wayland Session)

```bash
# 1. Build release binary
cargo build --release -p kestrel-desktop

# 2. Launch with startup & frame-time diagnostics against live lemond
./target/release/kestrel-desktop --measure-startup --measure-frames

# 3. Verify live Lemonade integration test
LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture
```

*Manual M3 Wayland sign-off checklist: multi-turn persistence across restart, code block Copy via Wayland clipboard, IME composition (`Enter` must not send mid-composition), fractional scaling, Edit/Regenerate/Delete, and `Ctrl+N` / `Ctrl+B` / `Ctrl+,` / `Esc` shortcuts.*

---

### M4 Model Management & Hardware Telemetry Verification Commands

```bash
# 1. Automated workspace gate (fmt + clippy + unit/storage/provider/UI/E2E tests)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. Live Lemonade M4 verification (non-destructive catalog, options, system-info, system-stats, downloads)
LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture

# 3. Live Hyprland/Wayland GUI sign-off with startup & frame-time diagnostics
cargo run --release -p kestrel-desktop -- --measure-startup --measure-frames
```

*Manual M4 Wayland sign-off checklist: browse full catalog (`All` / `Installed` / `Loaded` + search), test pull progress & cancel (or small test model pull + confirmed delete), configure open backend & `ctx_size` in per-model Options Drawer and verify `"Reload to apply"` + `"Reload Now"`, and verify `Settings → Hardware` polls `/v1/system-stats` every 5 s while visible and stops immediately on leaving the tab (0 idle repaints when hidden).*

---

### M6 Headless `--release` Virtualization & FTS5 Baselines (`2026-12-06`, Intel i7-8700K, `rustc 1.98.1`)

Measured via:
```bash
cargo test --release -p kestrel-desktop --test m6_end_to_end e2e_m6_virtualized_1000_message_load_and_streaming_benchmark -- --nocapture
cargo test --release -p kestrel-storage --test storage_integration sqlite_fts5_search_latency_on_10000_messages -- --nocapture
```

**1. Variable-Height `VirtualMessageList` (`1200×800`, 50% Markdown + Rust fenced code blocks, 30 streamed token deltas):**

| Conversation Size | Rendered Rows / Frame | SQLite Branch + Siblings Load (ms) | Stream Frame p50 (ms) | Stream Frame p95 (ms) | Stream Frame p99 (ms) | vs M3 p99 |
|---|---:|---:|---:|---:|---:|---:|
| **100 messages** | `8` | `1.09` | `0.28` | `0.34` | `0.35` | **8.4× faster** (`2.95` → `0.35`) |
| **500 messages** | `8` | `1.51` | `0.37` | `0.51` | `0.52` | **17.6× faster** (`9.17` → `0.52`) |
| **1,000 messages** | `8` | `3.01` | `0.45` | `0.60` | `0.61` | **< 16 ms target** (`26×` headroom) |

**2. SQLite FTS5 Search Latency (10,000 seeded messages across 20 conversations, `limit = 20`, 20 measured queries):**
- `p50 = 0.30 ms`, `p95 = 0.72 ms`, `p99 = 0.72 ms` (well below `< 20 ms` target).

### Commands for Live M6 Host Verification (Wayland + Live Lemonade)

```bash
# 1. Automated workspace gate
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. Live Lemonade regression gate
LEMONADE_TEST_URL=http://127.0.0.1:13305 cargo test -p kestrel-providers --test lemonade_live -- --ignored --nocapture

# 3. Live Hyprland/Wayland GUI sign-off (Dark & Light themes)
cargo run --release -p kestrel-desktop -- --measure-startup --measure-frames
```

*Manual M6 Wayland sign-off checklist: verify bundled **Inter** + **JetBrains Mono** typography and crisp vector icons across Dark & Light themes (zero `▯` chrome glyphs), redesigned airy sidebar + top-left floating model pill + rounded composer card, `Ctrl+K` Quick Search FTS5 + keyboard navigation (`Up`/`Down`/`Enter`/`Esc`), `< 1 / 2 >` branch switching after Edit/Regenerate, `Ctrl+Shift+N` Temporary Chat zero-disk isolation, `Ctrl++`/`=`/`-`/`0` UI zoom, `ArrowUp` empty-composer prompt recall, `Settings → Shortcuts`, Wayland clipboard copy/paste, IME composition, and fractional scaling.*
