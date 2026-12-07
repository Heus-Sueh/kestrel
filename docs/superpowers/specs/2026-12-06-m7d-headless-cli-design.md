# M7d — Headless CLI (`kestrel-cli`) Design Specification

**Date:** 2026-12-06  
**Branch:** `feat/m7d-headless-cli`  
**Status:** Active Implementation

## 1. Goal

Provide a fast, lean, zero-GUI headless CLI binary (`kestrel` in `apps/cli`) built directly on top of `kestrel-core`, `kestrel-storage`, and `kestrel-providers` — with **zero dependency on `kestrel-ui`, `egui`, or `eframe`**, and **zero new third-party crates**.

The CLI shares the exact same data layout (`kestrel.db`, `settings.toml`, `blobs/`, OS keyring service `"kestrel"`) as `kestrel-desktop`, allowing users, scripts, and future agent workflows (M8–M11) to drive Kestrel from the terminal.

## 2. Crate Boundaries & Security Invariants

- `apps/cli` (`kestrel-cli`) depends strictly on `kestrel-core`, `kestrel-storage`, `kestrel-providers`, and existing workspace crates (`tokio`, `tokio-util`, `serde`, `serde_json`, `dirs`, `thiserror`, `tracing`, `tracing-subscriber`).
- Inherits `[workspace.lints.rust] unsafe_code = "forbid"`.
- **Zero plaintext secrets on disk or in stdout/JSON output:** `providers list` / `--json` never emit raw API keys; only sanitized `SecretRef` descriptions or presence flags.
- **Safe-by-default MCP tool execution:**
  - `--mcp` opts into connecting enabled MCP servers from SQLite.
  - Default tool approval policy is **`deny`** (safe non-interactive default) unless the user explicitly passes `--tool-policy prompt` (interactive `[y/N]` confirmation on stderr/stdin) or `--tool-policy approve` / `--yes-approve-tools` (explicit automation opt-in).
- **Clean shutdown:** every command sends `AppCommand::Shutdown`, awaits `ControlEvent::ShutdownComplete` (killing any MCP child processes), and runs `SqliteStore::shutdown()` (WAL checkpoint) within bounded timeouts.

## 3. Command Surface

Global options (accepted before or after subcommand where unambiguous):
- `--data-dir <PATH>`: isolate SQLite, settings, blobs, and logs to `<PATH>`
- `--log-level <FILTER>`: `tracing` filter (defaults to `warn` in CLI so stdout stays clean)
- `--json`: emit machine-readable JSON on stdout
- `-h`, `--help`, `-V`, `--version`

Subcommands:
1. `chat [PROMPT]` (reads `stdin` when prompt is `-` or omitted and stdin is piped):
   - `--provider <ID>`, `--model <ID>`, `--conversation <ID>`, `--assistant <ID_OR_NAME>`
   - `--system <TEXT>`, `--ephemeral` (zero SQLite/FTS5 writes), `--show-reasoning`
   - `--mcp`, `--tool-policy <deny|prompt|approve>`, `--yes-approve-tools`
   - Streams tokens live to `stdout` via `Notify`-backed `RepaintSignal`; cancels cleanly on `Ctrl+C`.
2. `models list [--provider <ID>] [--all]`
3. `providers list` | `providers probe [--provider <ID>]`
4. `conversations list` | `conversations show <ID>` | `conversations search <QUERY> [--limit <N>]` | `conversations export <ID> [--format <md|json>] [--output <PATH>]`
5. `assistants list`
6. `mcp list` | `mcp probe <SERVER_ID>`
