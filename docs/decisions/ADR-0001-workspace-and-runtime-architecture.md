# ADR-0001: Lean Event-Driven Ports-and-Adapters Workspace Architecture

- **Status:** Accepted *(Revised post-M0 architectural review)*
- **Date:** 2026-11-29

## Context

Kestrel must be a fast, low-overhead, headless-first native Rust desktop application (`egui`/`eframe`) with clear separation between UI, application services, AI providers, and persistence. Three workspace & runtime architectures were evaluated:

1. **Approach 1 — Lean Event-Driven Ports-and-Adapters Workspace (5 crates):**
   `kestrel-core` (domain + port traits + headless services + reliable event runtime), `kestrel-providers` (HTTP/SSE adapters), `kestrel-storage` (SQLite/TOML/keyring adapters), `kestrel-ui` (passive `egui` views), and `kestrel-desktop` (composition root).
2. **Approach 2 — Hyper-Granular Workspace from Day 1 (11–12 crates + `xtask`):**
   Prematurely splits every domain concept into separate crates before live Lemonade integration validates boundaries.
3. **Approach 3 — Shared Reactive Snapshot Store (`ArcSwap`/`RwLock`):**
   Background workers mutate a central `AppState` snapshot read directly by `egui` every frame.

An M0 architecture review also caught two critical refinements to Approach 1:
- **Dependency inversion:** Having `kestrel-core` depend outward on `kestrel-providers` and `kestrel-storage` couples core business logic to HTTP and SQLite implementations. Inverting dependencies so adapters depend *inward* on `kestrel-core` ports makes `kestrel-core` truly independent and trivially testable with in-memory fakes.
- **Event delivery reliability:** Mixing high-frequency streaming tokens with mandatory lifecycle events in a single bounded queue risks dropping errors/completions under UI load. Separating an ordered `StreamDelta` coalescer from a reliable, never-dropped `ControlEvent` channel eliminates that failure mode.

## Decision

Adopt **Approach 1 with inverted Ports & Adapters dependencies and a split reliable-control / coalesced-delta event contract**:
- Dependency DAG:
  - `kestrel-core` → domain dependencies only (zero `egui`, `reqwest`, `rusqlite`, `keyring`).
  - `kestrel-ui → kestrel-core`
  - `kestrel-providers → kestrel-core`
  - `kestrel-storage → kestrel-core`
  - `kestrel-desktop → {kestrel-ui, kestrel-core, kestrel-providers, kestrel-storage}` (composition root).
- Enforce `unsafe_code = "forbid"` across workspace crates via `[workspace.lints.rust]` in root `Cargo.toml` + `[lints] workspace = true` in every member crate.

## Consequences

- **Positive:**
  - `kestrel-core` is 100% headless, fast to compile, and unit-testable with zero network/SQLite/windowing overhead.
  - Mandatory control events (errors, completion, cancellation, persistence confirmation) are never dropped, while streaming token deltas coalesce cleanly to ≤60 Hz without losing order.
  - Keeps 5 proportional crates instead of 12 premature packages.
- **Negative / Trade-offs:**
  - `kestrel-core` defines explicit port traits (`ConversationRepository`, `AiProvider`, `SecretStore`, etc.) and `kestrel-desktop` wires concrete adapters—small upfront trait boilerplate that pays back immediately in testability and decoupling.
