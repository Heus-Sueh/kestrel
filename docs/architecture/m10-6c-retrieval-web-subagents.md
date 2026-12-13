# M10.6c — Vector Retrieval, Native Web Tools, Isolated Subagents & Skill Packs

## 1. Overview

`M10.6c` completes the `M10.6` reliability and retrieval foundation before `M11 — Work Agent`, delivering four composable, zero-new-dependency capabilities across `kestrel-core`, `kestrel-storage`, `kestrel-providers`, `apps/desktop`, and `apps/cli`:

1. **Vector Storage, Embedding Cache, Incremental Indexing & Hybrid Retrieval (FTS5 + Vector + RRF)**
2. **Provider-Agnostic Native Web Search & Fetch Tools under `M10.6a` Trust Boundaries**
3. **Isolated Subagents, Subagent Goal Isolation & Hardware-Bounded Parallelism**
4. **Skill Packs & Plugin Packages with Secret Hygiene and Skill Instruction Isolation**

All workspace crates retain `#![forbid(unsafe_code)]`, Rust 2024 edition, and strict Ports & Adapters boundaries (`kestrel-core` has zero dependency on `reqwest`, `rusqlite`, or `egui`).

---

## 2. Vector Retrieval & SQLite `v8` Storage

- **Core Contracts (`crates/core/src/retrieval.rs`, `crates/core/src/ports/storage.rs`):**
  - `VectorStore` port abstracts dense vector persistence (`upsert_vector`, `delete_vectors_for_scope`, `list_scope_vectors`, `search_similar`), content-addressed caching (`get_cached_embedding`, `put_cached_embedding`), and incremental change detection (`get_indexed_sha256`).
  - `pack_f32_le` / `unpack_f32_le` serialize vectors into deterministic little-endian blobs in 100% safe Rust.
  - `IncrementalVectorIndexer` skips unchanged documents by `(doc_id, model_id) -> content_sha256`, reuses persisted `embedding_cache` entries across identical content hashes without invoking the embedding provider, and degrades cleanly (`degraded_no_provider = true`, zero errors) whenever no embedding provider/model is configured.
  - `HybridRetriever` fuses FTS5 lexical hits (`ProjectChunkHit`) with dense vector similarity via Reciprocal Rank Fusion (`rrf_fuse`, `k = 60.0`) and falls back transparently to pure FTS5 when embeddings are unavailable.
- **SQLite `v8` Migration (`crates/storage/src/migrations.rs`, `crates/storage/src/sqlite.rs`):**
  - `vector_entries` indexed by `(scope_key, model_id)` and `(id, model_id)` for strict project/session isolation.
  - `embedding_cache` keyed by `(content_sha256, model_id)` to avoid redundant embedding calls across restarts and duplicated files.
- **Runtime Wiring (`crates/core/src/runtime.rs`, `apps/desktop/src/main.rs`, `apps/cli/src/runtime.rs`):**
  - `CoreDependencies::with_vector_store` wires `SqliteStore` into both desktop and headless CLI runtimes; project RAG passes through `HybridRetriever` with zero-error FTS5 fallback.

---

## 3. Native Web Search & Fetch Tools

- **Core Domain & Tool Provider (`crates/core/src/web_tools.rs`, `crates/core/src/ports/provider.rs`):**
  - `WebSearchProvider` port with `WebSearchBackendKind` (`Searxng`, `Tavily`, `Exa`, `Custom(String)`), `WebSearchConfig` (`SecretRef`, never plaintext API keys), `WebSearchHit`, and `WebFetchResult`.
  - `validate_web_url` blocks non-HTTP(S) schemes (`file://`, `ftp://`, etc.), embedded credentials (`user:pass@`), loopback/link-local/RFC1918 SSRF targets, and plain HTTP unless explicitly opted in.
  - `extract_readable_text_from_html` strips `<script>`, `<style>`, `<noscript>`, `<svg>`, and HTML comments while extracting `<title>` and normalizing whitespace.
  - `WebToolProvider` implements `NativeToolProvider` (`web__search`, `web__fetch_page`) with `ToolSafetyClass::ExternalNetwork` (enforced by `PolicyGate` via `GoalScope::allow_network` -> `PolicyDenialCode::NetworkDisallowed`) and wraps every response in `wrap_untrusted_content(TrustSource::WebSearchResult | TrustSource::WebPage, ...)`.
- **HTTP Adapter (`crates/providers/src/web.rs`):**
  - `HttpWebSearchProvider` uses `reqwest` (`rustls`), validates every HTTP redirect hop against `validate_web_url` (preventing redirect-based SSRF), caps page downloads at `512 KiB`, rejects non-text binary MIME types, disables `HTTP_PROXY` strictly for loopback endpoints (e.g. local SearXNG), and redacts API keys from `Debug` output.

---

## 4. Isolated Subagents & Hardware-Bounded Parallelism

- **Orchestrator (`crates/core/src/subagents.rs`):**
  - `SubagentOrchestrator` derives an attenuated child `GoalContract` via `GoalContract::derive_subagent_contract`, intersecting paths, tool allowlists, mutation flags, and `allow_network` so a subagent can never widen parent permissions or mutate the parent contract.
  - `HardwareConcurrencyPolicy::from_hardware(&HostHardwareProfile)` bounds concurrency to detected RAM/VRAM: on GPUs with `<= 16 GiB` VRAM (such as AMD RX 7600 8 GiB), `max_concurrent_local_inference` defaults strictly to **`1`** while I/O-only subagents scale safely to `2..=4`.
  - Enforced via `tokio::sync::Semaphore` and integrated with `AgentEventDispatcher` lifecycle events (`AgentStarted`, `AgentCompleted`, `AgentFailed`, `AgentCancelled`).

---

## 5. Skill Packs & Plugin Packages

- **Manifest & Validation (`crates/core/src/skill_packs.rs`):**
  - Versioned `SkillPackManifest` (`SKILL_PACK_SCHEMA_VERSION = 1`) bundles `SKILL.md` entries and recommended MCP/tool descriptors (`SkillPackToolSpec`).
  - `validate_skill_pack` enforces valid unique slugs, strict secret hygiene (`env_refs` must reference `env:VAR_NAME`, rejecting plaintext keys), and `M10.6a` `isolate_skill_instructions` (rejecting skills containing system/policy/goal override directives).
  - `export_skill_pack_json`, `parse_skill_pack_json`, and `install_skill_pack` provide deterministic round-trip export and installation through `SkillStore`.

---

## 6. Verification Evidence

- `crates/core/tests/m10_6c_retrieval_subagents_packs.rs`: incremental indexing, persistent cache hits, RRF dual-match promotion, zero-error FTS5 fallback, RX 7600 `peak_active == 1` local-inference enforcement, bounded I/O parallelism, subagent policy confinement, and Skill Pack secret/injection validation.
- `crates/storage/tests/m10_6c_vector_storage.rs`: SQLite `v8` persistence across restarts, cosine similarity ranking, scope isolation, and `ON CONFLICT DO UPDATE`.
- `crates/providers/tests/m10_6c_web_tools_contract.rs`: `wiremock` contract tests for SearXNG, Tavily, Exa, HTML extraction, SSRF/scheme blocking, and Trust Boundary prompt-injection detection.
