# ADR-0003: SQLite WAL + Verified FTS5, Versioned TOML, Blobs & Strict Zero-Disk Secrets

- **Status:** Accepted *(Revised post-M0 architectural review)*
- **Date:** 2026-11-29

## Context

Upstream Jan AI splits persistence across per-thread `thread.json` + `messages.jsonl` files on desktop, SQLite on mobile, `settings.json`, webview `localStorage`, and the OS keyring. Kestrel has no WebView and requires crash-safe transactional writes, verifiable partial-stream persistence, verified FTS5 search, durable per-model user settings, and strict secret hygiene even on minimal Linux desktops without an active keyring daemon.

## Decision

Implement `kestrel-core` storage/secret ports inside `kestrel-storage` across four stores:
1. **SQLite (`rusqlite` bundled, WAL mode, `foreign_keys = ON`):** Single source of truth for conversations (`active_leaf_message_id`), tree-linked messages (`parent_id` with transactional subtree cascade on delete), providers (non-secret metadata), durable `model_user_settings` (separate from volatile `model_metadata_cache`), assistants, and `search_fts` (FTS5).
   - **Explicit FTS5 runtime verification:** M1 includes an automated startup/integration test proving `sqlite_compileoption_used('ENABLE_FTS5')` and executing a real FTS5 `CREATE VIRTUAL TABLE` + `MATCH` query on the compiled binary.
   - **Verifiable partial-stream cadence:** User prompt commits atomically before HTTP dispatch; streaming assistant rows checkpoint every **2 seconds OR 2 KiB** of new text and commit atomically on completion/stop/error; startup repair transitions orphaned `streaming`/`pending` rows to `stopped`.
2. **Versioned TOML (`settings.toml`, `schema_version = 1`):** Atomic write (`tmp` + `sync_all` + `rename`). Data path is read-only in UI (+ Open Folder) and configurable solely via `--data-dir`. **Reset Settings** resets `settings.toml` only.
3. **Content-addressed filesystem directory (`blobs/<sha256_prefix>/<sha256>`):** Reserved for M7 attachments referenced from SQLite `attachments`.
4. **Strict zero-disk secrets (`keyring` + `env:VAR_NAME` + session-only memory):** `providers.api_key_ref` stores only `"keyring:<key>"`, `"env:<VAR_NAME>"`, or `NULL` (session-only). When Linux lacks an active Secret Service daemon, Kestrel refuses plaintext disk writes and directs the user to `env:VAR_NAME` or session-only entry. Cross-platform keyring tests cover Linux (with/without daemon), Windows Credential Manager, and macOS Keychain.

## Consequences

- **Positive:**
  - Verifiable, bounded crash-recovery guarantees (≤2 s / ≤2 KiB worst-case streaming loss) and zero risk of plaintext API keys leaking to disk.
  - FTS5 availability is verified at runtime rather than assumed from compilation.
  - Durable per-model settings survive catalog refreshes and provider reloads.
- **Negative / Trade-offs:**
  - Requires disciplined SQL migrations and explicit tree-transaction tests for mid-edit / mid-regenerate failures.
  - Users on minimal Linux desktops without a keyring daemon must use `env:VAR_NAME` or session-only keys for remote providers.
