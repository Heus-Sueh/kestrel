# Architecture Overview

**Date:** 2026-11-29 *(Revised post-M0 architectural review)*  
**Selected Approach:** Approach 1 — Lean Event-Driven Ports-and-Adapters Workspace (see [ADR-0001](../decisions/ADR-0001-workspace-and-runtime-architecture.md)).

---

## 1. Design Philosophy

Kestrel is architected around four non-negotiable invariants:
1. **Native desktop speed first:** Fast startup, minimal idle CPU, low RAM footprint, and smooth UI frames during high-speed token streaming—measured against real hardware baselines and regression thresholds rather than dogma.
2. **Headless-first core with inverted dependencies (Ports & Adapters):** `kestrel-core` owns domain types, business services, and port traits without knowing anything about HTTP (`reqwest`), SQLite (`rusqlite`), or GUI (`egui`). Infrastructure crates depend *inward* on `kestrel-core`.
3. **Proportional modularity:** Start with 4 focused library crates + 1 thin composition-root desktop binary instead of 12 premature micro-crates. Extract additional crates only when real dependency boundaries or compile times justify it.
4. **Evidence over speculation:** Query backend capabilities dynamically from live Lemonade endpoints, preserve unknown server identifiers without hardcoding closed enums, and enforce real integration verification before closing milestones.

---

## 2. Cargo Workspace Layout *(Planned for M1+)*

```text
kestrel/
├── Cargo.toml                 # Workspace root (edition = "2024", resolver = "2", [workspace.lints.rust] unsafe_code = "forbid")
├── Cargo.lock
├── AGENTS.md
├── README.md
├── docs/
│   ├── research/
│   ├── architecture/
│   ├── decisions/
│   ├── implementation/
│   ├── benchmarks/
│   └── superpowers/specs/
├── apps/
│   └── desktop/               # crate: kestrel-desktop (composition root + thin eframe host)
└── crates/
    ├── core/                  # crate: kestrel-core (domain models, ports, headless services, event runtime, typed errors)
    ├── providers/             # crate: kestrel-providers (Lemonade & OpenAI-compat adapters implementing core provider ports)
    ├── storage/               # crate: kestrel-storage (SQLite WAL/FTS5, TOML, blobs, keyring implementing core storage ports)
    └── ui-egui/               # crate: kestrel-ui (design system, AccessKit semantics, passive views, incremental cached Markdown)
```

### Inverted Dependency Graph (Ports & Adapters)

```mermaid
flowchart TD
    desktop["apps/desktop (kestrel-desktop — Composition Root)"] --> ui["crates/ui-egui (kestrel-ui)"]
    desktop --> core["crates/core (kestrel-core — Domain + Ports)"]
    desktop --> providers["crates/providers (kestrel-providers — HTTP/SSE Adapters)"]
    desktop --> storage["crates/storage (kestrel-storage — SQLite/TOML/Keyring Adapters)"]

    ui --> core
    providers --> core
    storage --> core
```

### Workspace Lint Configuration (Mandatory in M1)

Because `#![forbid(unsafe_code)]` applies per crate rather than workspace-wide, root `Cargo.toml` defines:

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
```

And every workspace member crate (`apps/desktop`, `crates/core`, `crates/providers`, `crates/storage`, `crates/ui-egui`) inherits it explicitly:

```toml
[lints]
workspace = true
```

### Crate Responsibilities

| Crate | Owns | Explicitly Forbidden |
|---|---|---|
| **`kestrel-core`** | Domain models (`Conversation`, `Message`, `ProviderConfig`, `ModelInfo`, `ProviderCapabilities`, `ModelCapabilities`), port traits (`AiProvider`, `ModelLifecycle`, `ModelCatalog`, `ModelOptions`, `HardwareTelemetry`, `ConversationRepository`, `ProviderRepository`, `ModelSettingsRepository`, `SettingsStore`, `SecretStore`), `ProviderRegistry`, headless services (`ChatService`, `ModelService`, `ProviderService`, `SettingsService`, `HardwareService`), `AppCommand` / `ControlEvent` / coalesced `StreamDelta` runtime, `CancellationToken` registry, typed errors. | `egui`/`eframe`, `reqwest`, `rusqlite`, `keyring`, direct filesystem/network/SQLite I/O. |
| **`kestrel-storage`** | Implements core storage/secret ports: dedicated SQLite worker thread (`rusqlite` bundled, WAL + verified FTS5 + ordered `schema_migrations`), transactional CRUD & message-tree queries, atomic versioned `settings.toml`, content-addressed blob storage (`blobs/`), strict zero-disk secret adapter (`keyring` + `env:VAR_NAME` + session memory). | HTTP calls, provider logic, `egui` types, UI state. |
| **`kestrel-providers`** | Implements core provider ports: shared HTTP/SSE transport (`reqwest` `rustls` + `eventsource-stream`), TLS/URL validation, `LemonadeProvider` (`/v1/*` configurable prefix + SSE), `OpenAiCompatibleProvider`, typed error mapping into core `ProviderError`. | SQLite access, settings file I/O, UI rendering, conversation persistence. |
| **`kestrel-ui`** | Theme/design tokens, AccessKit semantic annotations, native reusable widgets, view state caches, incremental block-cached Markdown + `syntect` `LayoutJob`s, virtualized message list, keyboard shortcut routing, dispatching `AppCommand`s and applying flushed text deltas + control events. | Direct HTTP, SQLite, filesystem I/O, model loading, or `tokio::spawn` business workflows. |
| **`kestrel-desktop`** | Process entry point, CLI flags (`--data-dir`, `--log-level`, `--measure-startup`), `tracing-subscriber` setup, **composition root** (instantiates concrete `kestrel-storage` + `kestrel-providers` adapters and injects them into `kestrel-core`), launches `eframe::run_native`, drains shutdown cleanly. | Business logic or complex UI code. |

### Crate Expansion Triggers (When to Split Further)
- Extract `crates/provider-lemonade` and `crates/provider-openai` from `crates/providers` if implementations exceed ~2,500 LOC or diverge in protocol dependencies (e.g., native Anthropic Messages API in M5+).
- Extract `crates/hardware` if local OS telemetry fallback grows beyond a small module.
- Add `apps/cli` or `apps/mcp` in M7+ directly on top of `kestrel-core` + adapters without touching `kestrel-ui`.

---

## 3. Toolchain Policy & Dependency Analysis

### Toolchain Separation
- **MSRV:** `1.98.0` (required by `egui`/`eframe 0.38.0`, `fastframe v0.19.0`, and Rust 2024 edition).
- **Development toolchain (verified on host):** `rustc 1.98.1` / `cargo 1.98.1` *(note: newer stable Rust releases such as `1.100.1` are available as of 2026-11-29; `1.98.1` is the host-tested toolchain, not claimed as latest stable)*.
- **CI toolchain:** Validate both MSRV (`1.98.0`) and current stable in CI.
- **Dependency pinning:** Exact transitive versions are resolved and locked via `Cargo.lock`.

### Dependency Selection

| Need | Selected Crate(s) | Version Track | Rationale & Trade-offs |
|---|---|---|---|
| **Desktop GUI & Accessibility** | `egui`, `eframe`, `egui_extras` (`svg`) | `0.38.0` (MSRV 1.98) | Native GPU-accelerated immediate-mode GUI with built-in AccessKit accessibility bridge, SVG icon rasterization, and OS clipboard integration (`smithay-clipboard`/`arboard`) across Linux/Wayland, Windows, macOS. |
| **Desktop Ergonomics & UI (`fastframe`)** | `fastframe-fonts`, `fastframe-text`, `fastframe-emoji`, `fastframe-icons`, `fastframe-scroll`, `fastframe-ui`, `fastframe-ui-editor`, `fastframe-ui-diff` | `v0.19.0` (MIT, pinned git tag) | Strictly confined to `kestrel-ui`/`kestrel-desktop`: bundled Inter 4.001 + multi-weight families & OS script fallbacks, desktop font hinting/visuals, off-UI-thread platform colour emoji (`EmojiPlugin`), compile-time embedded Lucide SVG icons, native Linux/Wayland scroll physics, themed desktop UI primitives (`Dialog`, `Alert`, `Notifications`, `TabBar`, `Breadcrumb`, `Disclosure`, `Empty`, `Input`, `ResizablePanelGroup`, `Tree`, `Table`, `TextView`, `Button`, `Kbd`, `Tag`, `Progress`, `Slider`), zero-extra-dependency read-only `CodeEditor`, and virtualized Unified/Side-by-Side `Diff` viewer (`fastframe-ui-diff` + pure-Rust `similar`) bridged to Kestrel's WCAG AA Obsidian Dark & Warm Neutral Light palettes. |
| **Async Runtime** | `tokio`, `tokio-util` | `1.54.x` / `0.7.x` | Selective features only (`rt-multi-thread`, `macros`, `time`, `sync`—not `full`), `CancellationToken`, `TaskTracker`. |
| **HTTP & SSE** | `reqwest` (`rustls`, `stream`, `json`), `eventsource-stream`, `futures-core` | `0.13.x` / `0.2.x` | Pure-Rust TLS (`rustls`) avoids Linux OpenSSL version mismatches; `eventsource-stream` streams SSE incrementally without buffering full responses. |
| **Serialization** | `serde`, `serde_json`, `toml` | `1.x` / `0.8.x` | Standard serialization for provider payloads and versioned TOML settings. |
| **SQLite Storage** | `rusqlite` (`bundled`, `modern_sqlite`) | `0.43.x` | Bundled SQLite driven by a dedicated worker thread; M1 includes an explicit runtime test proving FTS5 table creation + `MATCH` queries work in the compiled binary. |
| **Platform Paths** | `dirs` | `6.x` | Resolves the OS home directory for optional read-only discovery of user-owned `~/.agents/skills` alongside Kestrel's own skills directory. |
| **Secrets** | `keyring` | `3.x` | Cross-platform OS credential store (Secret Service/KWallet on Linux, Credential Manager on Windows, Keychain on macOS). |
| **Errors** | `thiserror` | `2.x` | Structured, zero-overhead typed errors across library boundaries. |
| **Logging** | `tracing`, `tracing-subscriber` (`env-filter`) | `0.1.x` / `0.3.x` | Structured spans and low-overhead diagnostics with runtime log-level filtering. |
| **Markdown & Highlighting** | `pulldown-cmark` (`0.13`, `default-features = false`) + `syntect` (`5`, `default-features = false`, `features = ["default-fancy"]`) | M3 pinned | Pure-Rust CommonMark/GFM parsing + `fancy-regex` syntax highlighting (zero C `oniguruma` build dependency), driving [ADR-0004](../decisions/ADR-0004-egui-markdown-and-virtualization.md) incremental per-block caching (`frozen_blocks` + active trailing block) and cached `LayoutJob` code blocks strictly inside `kestrel-ui`. |
| **IDs & Time** | `ulid`, `time` (or `jiff`) | Lean | Monotonically sortable IDs for SQLite B-tree locality. |
| **Testing & Benchmarks** | `wiremock` (dev), `tempfile` (dev), `criterion` (dev) | Dev-only | Deterministic HTTP contract tests, isolated SQLite temp tests, and micro-benchmarks. |

*Explicitly avoided:* `sqlx`, `openssl`, embedded webview/JS engines, `anyhow` inside library crates (reserve for `apps/desktop` bootstrap only).

---

## 4. Technical Risks & Unknowns Register

| Risk / Unknown | Impact | Mitigation Strategy |
|---|---|---|
| **Lemonade route prefix (`/v1` vs `/api/v1`) & live payload shapes** | M2/M4 contract mismatches against installed `lemond`. | Default to `/v1` (current Lemonade docs reference), make prefix configurable, probe live endpoints at the start of M2, preserve unknown backend/recipe IDs as open strings, and capture live JSON/SSE fixtures. |
| **Lemonade not installed on dev host yet** | Blocks M2 live acceptance test until installed. | Install/verify before M2 sign-off; app starts cleanly and supports remote providers while Lemonade is absent. |
| **Queue saturation during fast streaming dropping lifecycle events** | Lost completion/error/cancel state or corrupted UI state. | Separate coalescible ordered text-delta buffer from mandatory reliable `ControlEvent` channel; flush text buffer strictly before emitting terminal control events. |
| **`egui` immediate-mode frame drops on long Markdown histories** | Violates primary native-speed goal. | Incremental per-block Markdown + `syntect` `LayoutJob` cache (freeze completed blocks; re-parse only active tail) + viewport virtualization (ADR-0004). |
| **Wayland/Hyprland (Omarchy Linux) behavioral quirks** | Broken scaling, resize, clipboard, IME, or shortcuts on primary host. | Dedicated Wayland verification checklist (fractional DPI, window resize, clipboard, IME, global shortcuts) executed in M1/M3/M6 on the actual desktop. |
| **Linux minimal WM without Secret Service keyring daemon** | Remote API key save fails if keyring daemon absent. | Strict zero-disk secret policy: refuse plaintext disk fallback, support `env:VAR_NAME` references and session-only memory keys with clear guidance; also verify Windows/macOS keyring flows. |
| **Remote provider credential exposure over plaintext HTTP** | API key leaked on non-local networks. | Enforce HTTPS (`rustls`) by default for non-loopback URLs; validate URLs; require explicit user confirmation before sending credentials over plain HTTP to non-loopback hosts. |
| **Mid-stream crash or failed mid-edit/mid-regenerate transaction** | Partial text loss or inconsistent message tree / FTS index. | Explicit checkpoint cadence (every 2 s or 2 KiB), transactional SQLite updates, startup orphan repair, and automated failure-injection tree-consistency tests. |
