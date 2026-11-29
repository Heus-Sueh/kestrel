# Kestrel *(working name)*

A native, high-performance desktop AI client written in Rust and `egui`/`eframe`, inspired by the core user experience of [Jan AI](https://github.com/janhq/jan) and engineered to eliminate the latency and memory overhead of web-based (Electron/WebView/React) frontends.

> **Current Milestone:** **M0 — Research and Specification** (revised post-review; pending final approval before starting M1). No application source code or Cargo workspace has been scaffolded yet.

## Core Goals

- **Native speed and low footprint:** Fast startup, minimal idle CPU, low RAM overhead (critical on 16 GiB systems running local LLMs), and smooth token streaming—validated against hardware baselines and regression thresholds.
- **Lemonade-first local inference:** First-class integration with [Lemonade Server](https://github.com/lemonade-sdk/lemonade) (`http://127.0.0.1:13305`, configurable prefix defaulting to `/v1`) for OpenAI-compatible streaming chat completions, native model lifecycle (`load`, `unload`, `pull`, `delete`, `/v1/downloads*`), open backend/recipe discovery (`/v1/system-info`), and hardware telemetry (`/v1/system-stats`).
- **Provider-agnostic & headless-first (Ports & Adapters):** `kestrel-core` owns domain models and port traits with zero HTTP/SQLite/`egui` dependencies; `kestrel-providers`, `kestrel-storage`, and `kestrel-ui` depend inward on `kestrel-core`, and `kestrel-desktop` wires them together.
- **Focused scope:** Delivers the essential daily-driver Jan workflow (chat/threads, assistants/system prompts, model discovery/pull/load/unload, OpenAI-compatible remote providers, hardware status, and core settings) without web-app bloat.

## Documentation Map

- [AGENTS.md](AGENTS.md) — Engineering rules, architectural boundaries, coding standards, and verification protocol.
- [Design Specification](docs/superpowers/specs/2026-11-29-kestrel-design.md) — Consolidated design document covering goals, scope, approaches, and trade-offs.
- [Jan Feature Inventory & Reference Analysis](docs/research/jan-feature-inventory.md) — Evidence-backed Jan AI feature inventory, Lemonade API findings, and Craft Anything methodology adaptation.
- [Jan UI & Interaction Map](docs/research/jan-ui-map.md) — Observable screens, navigation, wireframes, state transitions, shortcuts, and native `egui` design system.
- [Architecture Overview](docs/architecture/overview.md) — Workspace structure, crate boundaries, dependency analysis, and risk register.
- [Provider System Architecture](docs/architecture/provider-system.md) — Provider traits, capability detection, Lemonade integration, and OpenAI-compatible provider design.
- [Data Flow & Persistence](docs/architecture/data-flow.md) — Command/event loop, state diagrams, SQLite schema, migrations, secrets handling, and UI caching pipeline.
- [Performance Strategy & Baselines](docs/benchmarks/baseline.md) — Hardware profile, measurable targets, profiling methodology, and baseline log.
- [Implementation Roadmap](docs/implementation/roadmap.md) — Incremental M0–M7 milestones and acceptance criteria.
- **Architectural Decision Records:**
  - [ADR-0001: Lean Event-Driven Workspace Architecture](docs/decisions/ADR-0001-workspace-and-runtime-architecture.md)
  - [ADR-0002: Lemonade as Primary External Local Backend](docs/decisions/ADR-0002-lemonade-primary-local-backend.md)
  - [ADR-0003: SQLite WAL, TOML, Filesystem & Keyring Persistence](docs/decisions/ADR-0003-persistence-sqlite-toml-keyring.md)
  - [ADR-0004: Event-Driven egui Repaint, Block-Cached Markdown & Virtualization](docs/decisions/ADR-0004-egui-markdown-and-virtualization.md)

## Planned Build & Verification Commands *(M1+)*

Once M1 scaffolds the Cargo workspace, every milestone must pass:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

And to run the desktop application in development:

```bash
cargo run -p kestrel-desktop
```

## Independent Implementation Notice

Kestrel is an independent native Rust implementation with its own architecture and visual identity. No source code, branding, logos, or proprietary visual assets are copied from Jan AI.
