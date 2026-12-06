# M6 — UX Polish, Virtualization, Search, Branching & Modern Native Shell Implementation Plan

> **For agentic workers:** Execute task-by-task inline on `feat/m6-ux-virtualization-search-branching`, committing after each verified task, followed by a fresh whole-branch `pro` review before sign-off.

**Goal:** Deliver M6 roadmap capabilities (variable-height `VirtualMessageList`, `Ctrl+K` FTS5 Quick Search, `< 1/2 >` message branching, memory-only Temporary Chat, unified UI zoom, `ArrowUp` prompt recall, `Settings → Shortcuts`, and 1,000-msg / 10,000-msg FTS5 `--release` benchmarks) together with bundled **Inter** + **JetBrains Mono** + monochrome symbol fonts, pure vector icons, the Cool Slate & Cyan-Teal WCAG 2.2 AA palette, and the reference-inspired Sidebar/Home/Composer shell redesign.

**Architecture:** Preserve Kestrel's strict inverted DAG (`kestrel-core` zero HTTP/SQLite/egui; `kestrel-ui` zero I/O). Extend `ConversationRepository` with batched sibling listing (`list_branch_siblings`) and bounded leaf switching (`switch_active_branch`), emit a dedicated `ControlEvent::ConversationBranchInfo` on load/edit/regenerate/delete/switch, add `SearchConversations`/`SearchResults` and zero-SQLite `SendEphemeralMessage` to `AppCore`, and layer bundled OFL fonts, vector icons, `VirtualMessageList`, and `search_modal` cleanly into `kestrel-ui`.

**Tech Stack:** Rust 2024 (`MSRV 1.95.0`, `unsafe_code = "forbid"`), `egui`/`eframe 0.37.0`, `rusqlite 0.43` (WAL + FTS5), `tokio`, `pulldown-cmark`, `syntect`, SIL OFL 1.1 fonts (`Inter`, `JetBrains Mono`, `NotoSansSymbols`, `NotoSansSymbols2`).

**Spec:** `docs/superpowers/specs/2026-12-06-m6-ux-virtualization-search-branching-design.md`

## Global Constraints

- `unsafe_code = "forbid"` across all workspace crates; zero new Rust crate dependencies.
- `kestrel-core` MUST NOT depend on `kestrel-storage`, `kestrel-providers`, `rusqlite`, `reqwest`, or `egui`; `kestrel-ui` MUST NOT perform I/O.
- Bundled fonts MUST come strictly from the user-approved SIL OFL 1.1 list (**Inter** + **JetBrains Mono**, plus monochrome `NotoSansSymbols`/`NotoSansSymbols2` fallback); NEVER use Adwaita fonts; preserve `"egui-icons"`.
- Zero decorative unimplemented UI controls (no fake Projects, fake `+` attachment, or fake voice microphone).
- All Dark & Light palette pairs MUST pass WCAG 2.2 AA (`>= 4.5:1` text/links/status/accent buttons; `>= 3.0:1` `border_control` and `focus_ring`).
- Event-driven repaint only (`needs_repaint == false` at idle across all views, including virtualized 1,000-msg threads and closed `Ctrl+K` modal).
- Temporary chats MUST write **0 rows** to SQLite `conversations`, `messages`, and `search_fts`.

## Review Focus

1. **`Ctrl+Shift+N` shadowed by `Ctrl+N`:** `egui`'s `consume_shortcut` uses `Modifiers::matches_logically` — `Ctrl+Shift+N` MUST be checked before `Ctrl+N` or it opens a persisted chat instead of a temporary chat.
2. **Regenerated `< 2/2 >` sibling freshness:** `handle_regenerate_message_cmd` emits `ConversationLoaded` before `append_message`; `ConversationBranchInfo` MUST also be emitted immediately after `append_message` in `run_persisted_chat_turn` and `handle_edit_message_cmd`.
3. **Ephemeral stream isolation:** If a user discards or switches away from an active Temporary Chat, incoming `GenerationStarted`/`StreamDelta`/`GenerationCompleted` events MUST NOT hijack `quick_stream` or stall in `pending_stream_deltas`.
4. **Virtual scroll stability:** `VirtualMessageList` MUST use `if spacer > 0.0 { ui.add_space(spacer); }` (never `allocate_space` at 0.0), offset `viewport` by the `14.0` top margin, snap on `pending_scroll_to_bottom`, and only disengage `sticky_scroll` on genuine user scroll/pointer/key interaction.
5. **SQL branch edge cases:** `list_branch_siblings` MUST handle `parent_id IS NULL` roots in a single batched query (no N+1 on 1,000-msg loads); `switch_active_branch` MUST filter strictly to leaves (`NOT EXISTS` child) ordered by `created_at DESC, depth DESC, rowid DESC` with a `depth < 100000` cycle guard.

---

### Task 1: Core & Storage M6 Plumbing (Branching, FTS5 Search, Ephemeral Streams)

**Files:**
- Modify: `crates/core/src/domain.rs`
- Modify: `crates/core/src/ports/storage.rs`
- Modify: `crates/core/src/events.rs`
- Modify: `crates/core/src/runtime.rs`
- Modify: `crates/storage/src/sqlite.rs`
- Test: `crates/storage/tests/storage_integration.rs`
- Create: `crates/core/tests/m6_search_branching_ephemeral.rs`

**Interfaces:**
- Produces:
  - `kestrel_core::domain::MessageBranchInfo { pub sibling_ids: Vec<MessageId>, pub active_index: usize }`
  - `ConversationRepository::list_branch_siblings(&self, conversation_id: &ConversationId, branch: &[Message]) -> BoxFuture<'_, Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>>`
  - `ConversationRepository::switch_active_branch(&self, conversation_id: &ConversationId, target_message_id: &MessageId) -> BoxFuture<'_, Result<MessageId, StorageError>>`
  - `AppCommand::SwitchMessageBranch { conversation_id, target_message_id }`
  - `AppCommand::SearchConversations { request_id, query, limit }`
  - `AppCommand::SendEphemeralMessage { conversation_id, assistant_message_id, provider_id, model_id, history, system_prompt, params }`
  - `ControlEvent::ConversationBranchInfo { conversation_id, branch_siblings }`
  - `ControlEvent::SearchResults { request_id, query, hits }`

- [ ] **Step 1:** Add failing storage integration tests in `crates/storage/tests/storage_integration.rs` covering root (`parent_id IS NULL`) & assistant sibling ordering, `switch_active_branch` leaf selection across uneven depths, and batched query behavior.
- [ ] **Step 2:** Add `MessageBranchInfo`, port trait methods (with default impls for mock compatibility), commands, and events in `kestrel-core`.
- [ ] **Step 3:** Implement single-query `list_branch_siblings` and bounded leaf-selecting `switch_active_branch` in `crates/storage/src/sqlite.rs`.
- [ ] **Step 4:** Write failing core tests in `crates/core/tests/m6_search_branching_ephemeral.rs` for `SearchConversations` (empty short-circuit, FTS5 forwarding), `SwitchMessageBranch` (busy guard, branch reload + `ConversationBranchInfo`), immediate `ConversationBranchInfo` on `EditMessage`/`RegenerateMessage`, and `SendEphemeralMessage` (streaming, cancel, capability filtering, **0** repo writes).
- [ ] **Step 5:** Implement handlers in `crates/core/src/runtime.rs`, run `cargo test --workspace --offline` + `clippy`, and commit.

---

### Task 2: Bundled Inter + JetBrains Mono Fonts, Vector Icons & Cool Slate/Cyan Palette

**Files:**
- Create: `crates/ui-egui/assets/fonts/Inter-Regular.ttf` (or `InterVariable.ttf` — official SIL OFL 1.1)
- Create: `crates/ui-egui/assets/fonts/JetBrainsMono-Regular.ttf` (official lean SIL OFL 1.1)
- Create: `crates/ui-egui/assets/fonts/NotoSansSymbols-Regular.ttf`
- Create: `crates/ui-egui/assets/fonts/NotoSansSymbols2-Regular.ttf`
- Create: `crates/ui-egui/assets/fonts/OFL.txt`
- Create: `crates/ui-egui/src/icons.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Modify: `crates/ui-egui/src/theme.rs`
- Test: `crates/ui-egui/tests/shell_behavior.rs`

**Interfaces:**
- Produces:
  - `kestrel_ui::theme::install_fonts(ctx: &egui::Context)` (called idempotently inside `apply_theme`)
  - `kestrel_ui::icons::{Icon, icon_atom, paint_icon}`

- [ ] **Step 1:** Fetch official SIL OFL 1.1 `Inter` and lean `JetBrainsMono-Regular.ttf` (plus copy local `NotoSansSymbols-Regular.ttf` & `NotoSansSymbols2-Regular.ttf` and write `OFL.txt`) into `crates/ui-egui/assets/fonts/`. Verify TTF headers (`sfnt` magic) and compact sizes.
- [ ] **Step 2:** Implement `install_fonts(ctx)` in `crates/ui-egui/src/theme.rs` (preserving `"egui-icons"`, setting `Inter` as primary `Proportional`, `JetBrainsMono` as primary `Monospace`, `NotoSansSymbols`/`Symbols2` as fallbacks) and update `ThemeTokens::dark()`, `ThemeTokens::light()`, `user_bubble_fill`, `surface_selected`, and `visuals()` to Paleta 2.
- [ ] **Step 3:** Create `crates/ui-egui/src/icons.rs` with crisp geometric vector icons painted via `egui::Painter`.
- [ ] **Step 4:** Add/verify font-installation and full WCAG 2.2 AA contrast tests in `crates/ui-egui/tests/shell_behavior.rs`, run workspace tests + `clippy`, and commit.

---

### Task 3: Reference-Inspired Shell Redesign, Unified Zoom, Prompt Recall & Shortcuts Tab

**Files:**
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/sidebar.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Modify: `crates/ui-egui/tests/shell_behavior.rs`
- Modify: `crates/ui-egui/tests/chat_ui.rs`

**Interfaces:**
- Produces:
  - `SettingsTab::Shortcuts`
  - `UiViewState::zoom_in()`, `zoom_out()`, `zoom_reset()`
  - `UiViewState::begin_temporary_chat()`, `discard_temporary_chat()`
  - `UiViewState::recall_previous_prompt()`
  - Redesigned borderless vector-icon sidebar + top-left floating model pill + unified rounded composer card (`Ask Kestrel…`, left `Params` + `Temporary` controls, right circular `Send ↑` / `Stop ■`).

- [ ] **Step 1:** Add `SettingsTab::Shortcuts`, zoom helpers, `last_submitted_prompt` recall, and temporary-chat state transitions (`ephemeral`, `ephemeral_stream_ids`) in `state.rs`.
- [ ] **Step 2:** Redesign `sidebar.rs` with borderless vector-icon rows + right-aligned `shortcut_text` (`New Chat`, `Temporary Chat`, `Search`, `Models`, `Providers`, `Settings`), clean `Chats` section with hover/selection/focus `Edit` & `Del`, and vector collapse button.
- [ ] **Step 3:** Redesign `chat_view.rs` empty home state & floating composer (top-left model pill, clean centered heading, rounded composer card with vector `Sliders` Params toggle, `Temporary` toggle, circular `Send`/`Stop`, and `ArrowUp` empty-composer recall).
- [ ] **Step 4:** Wire `Ctrl+Shift+N` (checked *before* `Ctrl+N`), `Ctrl+K`, `Ctrl++`/`=`/`-`/`0` zoom, and `SettingsTab::Shortcuts` in `app.rs`. Update intentionally changed sidebar/home label assertions in `shell_behavior.rs` (keeping `Ctrl+N` `CreateConversation` behavior intact for `chat_ui.rs`).
- [ ] **Step 5:** Run full workspace tests + `clippy` and commit.

---

### Task 4: `VirtualMessageList`, Quick Search Modal (`Ctrl+K`), `< 1/2 >` Branching & Temporary Chat UI

**Files:**
- Create: `crates/ui-egui/src/virtual_list.rs`
- Create: `crates/ui-egui/src/search_modal.rs`
- Modify: `crates/ui-egui/src/lib.rs`
- Modify: `crates/ui-egui/src/state.rs`
- Modify: `crates/ui-egui/src/chat_view.rs`
- Modify: `crates/ui-egui/src/app.rs`
- Create: `crates/ui-egui/tests/m6_ux_virtualization_ui.rs`

**Interfaces:**
- Produces:
  - `VirtualMessageListCache` with `visible_range`, `last_rendered_count`, `record_measured_height`, `invalidate_message`
  - `render_quick_search_modal(ctx, state, tokens, on_command)`
  - Inline `< 1 / 2 >` branch switcher in `chat_view.rs` dispatching `AppCommand::SwitchMessageBranch`
  - Full Temporary Chat UI (banner badge, in-memory `SendEphemeralMessage`, in-memory `Params` & `Regenerate`, zero persisted-only action leaks)

- [ ] **Step 1:** Implement `crates/ui-egui/src/virtual_list.rs` (`VirtualMessageListCache` + height estimator + binary search + `show_viewport` integration using `if spacer > 0.0 { ui.add_space(spacer); }`, `14.0` top pad accounting, non-animated `pending_scroll_to_bottom`, and user-input-gated `dragged_up`).
- [ ] **Step 2:** Wire `VirtualMessageList` and `< 1 / 2 >` branch switcher into `crates/ui-egui/src/chat_view.rs`, plus Temporary Chat banner, in-memory `Params`/`Regenerate`, and persisted-only action gating.
- [ ] **Step 3:** Implement `crates/ui-egui/src/search_modal.rs` (`egui::Modal`, auto-focus, `120 ms` debounced `SearchConversations`, monotonic `request_id` filtering, Quick Actions + FTS5 hits, `ArrowUp`/`ArrowDown`/`Enter`/`Esc`) and wire into `app.rs` Escape cascade.
- [ ] **Step 4:** Write comprehensive tests in `crates/ui-egui/tests/m6_ux_virtualization_ui.rs` (1,000-msg virtualization culling + zero idle repaints, `Ctrl+K` search keyboard flow, `< 1/2 >` switching, Temporary Chat isolation, `Ctrl+Shift+N` vs `Ctrl+N`, zoom shortcuts, `ArrowUp` recall, Shortcuts tab, `320×240` @ `1.50×`).
- [ ] **Step 5:** Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --offline -- -D warnings`, and `cargo test --workspace --offline`, then commit.

---

### Task 5: Desktop E2E Tests, `--release` Benchmarks, Baseline Docs & Whole-Branch Review

**Files:**
- Create: `apps/desktop/tests/m6_end_to_end.rs`
- Modify: `docs/benchmarks/baseline.md`

- [ ] **Step 1:** Write `apps/desktop/tests/m6_end_to_end.rs` covering:
  - Temporary chat end-to-end with real `SqliteStore` + mock provider verifying **0 rows** in `conversations`, `messages`, and `search_fts` after full streaming exchange.
  - Branch creation (`EditMessage`/`RegenerateMessage`) + `SwitchMessageBranch` + FTS5 `SearchConversations` end-to-end.
  - Headless `--release` benchmark test measuring:
    - 1,000-message SQLite load + virtualized streaming frame `p50`/`p95`/`p99` (`p99 < 16 ms`) + visible rendered count `<= 25`
    - 10,000-message SQLite FTS5 `search_fts` latency (`< 20 ms` target)
- [ ] **Step 2:** Run `--release` benchmarks (`cargo test --release -p kestrel-desktop --test m6_end_to_end -- --nocapture`) and record real measured numbers + live Wayland M6 sign-off checklist in `docs/benchmarks/baseline.md`.
- [ ] **Step 3:** Commit Task 5 and run a fresh whole-branch `pro` code review covering every commit from `main` to `HEAD`, fixing any Critical/Important findings cleanly before handing off for live Lemonade + Wayland GUI verification.
