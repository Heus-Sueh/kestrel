# M6 Design Specification — UX Polish, Virtualization, Search, Branching & Modern Native Shell

**Date:** 2026-12-06  
**Milestone:** `M6 — UX Polish, Virtualization, Accessibility & Performance Refinement`  
**Branch:** `feat/m6-ux-virtualization-search-branching` (branched from `main @ d10ac9b`)  
**Status:** Approved by user (2026-12-06) — Inter + JetBrains Mono, Cool Slate/Cyan-Teal Palette, Approach A  

---

## 1. Goals & Scope

Deliver all M6 roadmap requirements from `docs/implementation/roadmap.md` together with a modern bundled typography system and a targeted Mode B interface redesign guided by `interface-design-guidelines`, `egui-ui-design`, and the user's visual layout reference (`uploaded_media_1796564844092.jpg`):

1. **Modern Bundled Typography & Vector Icon Primitives (`kestrel-ui`):**
   - Bundle official SIL OFL 1.1 fonts directly in `crates/ui-egui/assets/fonts/`: **`Inter`** (`Inter-Regular.ttf` / `InterVariable.ttf`) for UI sans-serif, **`JetBrains Mono`** (`JetBrainsMono-Regular.ttf`) for code/monospace, and `NotoSansSymbols-Regular.ttf` + `NotoSansSymbols2-Regular.ttf` for monochrome symbol fallback so Kestrel renders identically across Linux, Windows, and macOS with zero missing-glyph boxes (`▯`) on UI chrome or monochrome Unicode symbols.
   - Replace ad-hoc text bullets/glyphs with crisp geometric vector icons painted via `egui::Painter` inside `egui::Atom::paint`.
2. **Cool Slate & Cyan-Teal Palette (Dark + Light, WCAG 2.2 AA):**
   - Adopt the user-selected cool palette inspired by the reference: crisp white canvas + soft ice-cyan sidebar in Light mode; deep cool slate canvas + deeper slate sidebar in Dark mode; rich WCAG AA cyan-teal primary accent in both themes.
   - Preserve Kestrel's independent brand identity (no Jan branding, logos, or decorative unimplemented buttons).
3. **Reference-Inspired Shell Redesign (`interface-design-guidelines` Mode B):**
   - **Sidebar:** airy borderless left-aligned ghost navigation rows with vector icons and right-aligned keyboard shortcut hints (`New Chat`, `Temporary Chat`, `Search`, `Models`, `Providers`, `Settings`); clean **Chats** section with contextual hover/selection/focus `Edit` and `Del` actions instead of permanent per-row clutter; minimal top-right sidebar collapse toggle; compact bottom provider status pill.
   - **Empty / Home Canvas & Unified Composer:** floating top-left model selector pill, generous centered heading (`"How can I help you today?"`), and a single rounded composer card (`"Ask Kestrel…"`) with real left-side controls (**Params** sliders toggle, **Temporary Chat** toggle on empty draft) and circular accent **Send** (`↑`) / destructive **Stop** (`■`) button on the right. Zero decorative controls (no fake *Projects*, fake `+` attachment, or fake voice microphone).
4. **Variable-Height Message Virtualization (`VirtualMessageList`):**
   - Viewport-culled variable-height conversation renderer in `crates/ui-egui/src/virtual_list.rs` validated at **1,000+ messages** (`p99 < 16 ms` in `--release`) with sticky auto-scroll and zero idle repaints.
5. **Quick Search (`Ctrl+K`) backed by SQLite FTS5:**
   - Keyboard-first `egui::Modal` searching persisted conversations/messages via `ConversationRepository::search_fts` + quick navigation actions (*New Chat*, *Temporary Chat*, *Models*, *Providers*, *Settings*) with `ArrowUp`/`ArrowDown`/`Enter`/`Esc`.
6. **Message Branching / Versioning UI (`< 1/2 >`):**
   - Expose the persisted `parent_id` / `active_leaf_message_id` tree in the chat UI with `< 1/2 >` sibling switchers on any message that has siblings (created by Edit or Regenerate), backed by transactional `SwitchMessageBranch`.
7. **Temporary (Ephemeral) Chats:**
   - First-class memory-only chat mode (`Ctrl+Shift+N` or sidebar/composer toggle) that streams through the full provider/capability pipeline without writing a single row to SQLite `conversations`, `messages`, or `search_fts`.
8. **Keyboard Ergonomics, UI Zoom, Prompt Recall & Settings → Shortcuts:**
   - Global `Ctrl++`/`Ctrl+=`, `Ctrl+-`, `Ctrl+0` zoom unified with `AppSettings.font_scale` (`0.85×`–`1.60×`).
   - `ArrowUp` on empty focused composer recalls the last user prompt.
   - New `Settings → Shortcuts` tab listing all shortcuts clearly (`Ctrl` on Linux/Windows, `Cmd` on macOS).
   - Updated headless `--release` benchmarks (1,000-msg virtualization + 10,000-msg FTS5 search) and Wayland sign-off checklist in `docs/benchmarks/baseline.md`.

### Explicit Non-Goals (Deferred to M7)
- Assistant profiles, Projects folders, file/image attachments (`+`), voice dictation/mic, MCP/tool calling, and conversation export/import remain out of scope for M6 per `docs/implementation/roadmap.md`.

---

## 2. Typography, Icons & Palette (`crates/ui-egui`)

### 2.1 Bundled Fonts (`crates/ui-egui/assets/fonts/`)
- **`Inter`** (`Inter-Regular.ttf` / `InterVariable.ttf`, SIL OFL 1.1 — official upstream `rsms/inter` / Google Fonts) → primary `FontFamily::Proportional`.
- **`JetBrains Mono`** (`JetBrainsMono-Regular.ttf`, SIL OFL 1.1 — official upstream `JetBrains/JetBrainsMono`, lean standard build without heavy NerdFont icon bloat) → primary `FontFamily::Monospace`.
- `NotoSansSymbols-Regular.ttf` (~222 KB, SIL OFL 1.1) & `NotoSansSymbols2-Regular.ttf` (~656 KB, SIL OFL 1.1) → fallback behind both `Proportional` and `Monospace` (ahead of egui's defaults) to render arrows, geometric marks, dingbats, and monochrome Unicode symbols cleanly without `▯`.
- Include `crates/ui-egui/assets/fonts/OFL.txt` attributing the SIL OFL 1.1 licenses for Inter, JetBrains Mono, and Noto Sans Symbols.
- `install_fonts(ctx: &egui::Context)` runs idempotently once per `Context` (tracked in `ctx.data_mut` alongside theme install) inside `apply_theme`, preserving egui's built-in `"egui-icons"` fallback family so both `kestrel-desktop` and headless `kestrel-ui` tests automatically use the exact same typography.
- **Note on variable fonts & color emojis:** `egui 0.37` uses `skrifa` + `harfrust` + `vello_cpu`, which supports both static and variable TTF fonts (`Inter`) natively; COLR/CBDT color bitmap fonts (`NotoColorEmoji.ttf`) are deliberately not loaded, and all app chrome icons are pure vector shapes painted via `egui::Painter`.

### 2.2 Vector Icon Primitives (`crates/ui-egui/src/icons.rs`)
- Pure `egui::Painter` helpers returning `egui::Atom<'static>` via `Atom::paint(Vec2::splat(size), ...)`:
  - `Icon::NewChat` (rounded speech bubble with subtle `+` or pen stroke)
  - `Icon::TemporaryChat` (dashed circle / ghost clock)
  - `Icon::Search` (magnifying glass)
  - `Icon::Models` (2×2 clean rounded grid)
  - `Icon::Providers` (two linked nodes / plug)
  - `Icon::Settings` (clean 6-tooth gear ring)
  - `Icon::SidebarToggle` (sidebar panel split rectangle)
  - `Icon::Sliders` (two horizontal slider lines with knobs — for composer `Params`)
  - `Icon::SendArrow` (crisp upward arrow `↑`)
  - `Icon::StopSquare` (rounded stop square `■`)
  - `Icon::ChevronLeft` / `Icon::ChevronRight` (branch switcher `<` / `>`)
  - `Icon::ChevronUpDown` (model selector pill indicator)
  - `Icon::Edit` / `Icon::Trash` (compact hover/focus chat row actions)
- Every icon button pairs the vector icon with either a visible text label or an explicit `WidgetInfo::labeled(...)` + `.on_hover_text(...)` tooltip.

### 2.3 Cool Slate & Cyan-Teal Palette (`crates/ui-egui/src/theme.rs`)
All pairs mathematically verified for WCAG 2.2 AA (`≥ 4.5:1` for text/links/status/accent buttons, `≥ 3.0:1` for `border_control` and `focus_ring`):

| Token | Dark Mode (Cool Slate) | Light Mode (Crisp Ice) |
|---|---|---|
| `bg_canvas` | `rgb(20, 23, 28)` | `rgb(255, 255, 255)` |
| `bg_sidebar` | `rgb(15, 18, 23)` | `rgb(234, 246, 251)` |
| `bg_elevated` | `rgb(30, 35, 42)` | `rgb(255, 255, 255)` |
| `bg_input` | `rgb(24, 28, 34)` | `rgb(244, 248, 251)` |
| `user_bubble_fill` | `rgb(34, 41, 49)` | `rgb(236, 245, 249)` |
| `surface_selected` | `rgb(38, 49, 58)` | `rgb(212, 235, 245)` |
| `text_primary` | `rgb(238, 242, 246)` | `rgb(18, 24, 33)` |
| `text_secondary` | `rgb(171, 182, 196)` | `rgb(72, 84, 100)` |
| `text_muted` | `rgb(152, 164, 180)` | `rgb(90, 102, 118)` |
| `accent_primary` | `rgb(10, 128, 158)` | `rgb(8, 124, 152)` |
| `accent_text` | `rgb(255, 255, 255)` | `rgb(255, 255, 255)` |
| `hyperlink_color` | `rgb(86, 204, 228)` | `rgb(6, 110, 136)` |
| `selection.bg_fill` | `rgb(21, 74, 92)` | `rgb(208, 238, 247)` |
| `status_ok` | `rgb(94, 212, 148)` | `rgb(19, 115, 68)` |
| `status_warn` | `rgb(245, 194, 107)` | `rgb(150, 74, 12)` |
| `status_error` | `rgb(242, 129, 129)` | `rgb(186, 40, 46)` |
| `border_subtle` | `rgb(64, 74, 88)` | `rgb(204, 218, 226)` |
| `border_control` | `rgb(118, 130, 146)` | `rgb(122, 136, 150)` |
| `border_focus` | `rgb(10, 128, 158)` | `rgb(8, 124, 152)` |
| `focus_ring` | `rgb(255, 255, 255)` | `rgb(18, 24, 33)` |

---

## 3. Core & Storage Architecture (`kestrel-core` + `kestrel-storage`)

Preserves the strict inverted DAG (`kestrel-core` has zero HTTP/SQLite/egui dependencies; `kestrel-ui` has zero I/O).

### 3.1 Message Branching (`< 1/2 >`)
- **Domain (`crates/core/src/domain.rs`):**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct MessageBranchInfo {
      pub sibling_ids: Vec<MessageId>,
      pub active_index: usize,
  }
  ```
- **Storage Port (`crates/core/src/ports/storage.rs`):**
  - `list_branch_siblings(&self, conversation_id: &ConversationId, branch: &[Message]) -> BoxFuture<'_, Result<BTreeMap<MessageId, MessageBranchInfo>, StorageError>>`
    - Default impl returns `Ok(BTreeMap::new())` for backward compatibility with existing mock repos.
    - `SqliteStore` runs a **single batched query** per conversation (avoiding N+1 queries on 1,000-message loads), grouping siblings by `parent_id` (handling `NULL` roots cleanly in Rust/SQL without `= NULL` pitfalls), ordered deterministically by `(created_at ASC, rowid ASC)`, and inserts entries for active-branch messages where `sibling_ids.len() > 1`.
  - `switch_active_branch(&self, conversation_id: &ConversationId, target_message_id: &MessageId) -> BoxFuture<'_, Result<MessageId, StorageError>>`
    - Verifies `target_message_id` belongs to `conversation_id`, walks downward via a bounded recursive CTE (`depth < 100000`) filtered strictly to **leaves** (`NOT EXISTS (SELECT 1 FROM messages c WHERE c.parent_id = d.id)`), selects the latest leaf ordered by `created_at DESC, depth DESC, rowid DESC LIMIT 1` (matching `sqlite.rs:1486`), and transactionally sets `conversations.active_leaf_message_id = leaf_id`.
- **Commands & Events (`crates/core/src/events.rs`):**
  - `AppCommand::SwitchMessageBranch { conversation_id: ConversationId, target_message_id: MessageId }`
  - `ControlEvent::ConversationBranchInfo { conversation_id: ConversationId, branch_siblings: BTreeMap<MessageId, MessageBranchInfo> }`
    - Kept as a dedicated reliable control event emitted immediately after `ConversationLoaded` AND immediately after `append_message` in `EditMessage` / `RegenerateMessage` (so newly regenerated `< 2/2 >` siblings appear immediately without waiting for a reload, and existing `ConversationLoaded` match sites stay backward-compatible).
  - `AppCore` rejects `SwitchMessageBranch` with a clear `CoreError::Busy` message if a stream is active for `conversation_id`; otherwise updates the active leaf and emits `ConversationLoaded` + `ConversationBranchInfo`.

### 3.2 Quick Search (`Ctrl+K`, FTS5)
- **Commands & Events (`crates/core/src/events.rs`):**
  - `AppCommand::SearchConversations { request_id: u64, query: String, limit: usize }`
  - `ControlEvent::SearchResults { request_id: u64, query: String, hits: Vec<SearchHit> }`
- **Core Runtime (`crates/core/src/runtime.rs`):**
  - Trims `query`; if empty, emits `SearchResults { request_id, query, hits: Vec::new() }` immediately without querying SQLite.
  - Otherwise calls `conversation_repo.search_fts(&trimmed, limit.clamp(1, 50))` asynchronously and emits `SearchResults`.
  - Errors are emitted via `ControlEvent::Error` without mutating or closing the modal.
- **UI (`crates/ui-egui/src/search_modal.rs`):**
  - Monotonic `search_request_id` drops stale out-of-order responses (`request_id < latest`).
  - Short input debounce (`120 ms` via `ctx.request_repaint_after` only while a pending debounce timer is armed; zero idle repaints once fired or closed) avoids hammering SQLite on every keystroke while feeling instant.
  - Keyboard-only navigation: `ArrowDown` / `ArrowUp` cycles across matching Quick Actions and FTS5 conversation hits; `Enter` executes the highlighted action or opens the highlighted conversation (`AppCommand::LoadConversation`); `Esc` or backdrop click closes and restores focus cleanly.

### 3.3 Temporary (Ephemeral) Chats
- **Zero-Disk Guarantee:** Temporary chats NEVER call `create_conversation`, `append_message`, `checkpoint_message`, `finalize_message`, `update_conversation`, or `search_fts`.
- **Command (`crates/core/src/events.rs`):**
  ```rust
  SendEphemeralMessage {
      conversation_id: ConversationId,
      assistant_message_id: MessageId,
      provider_id: ProviderId,
      model_id: ModelId,
      history: Vec<ChatMessage>,
      system_prompt: String,
      params: SamplingParams,
  }
  ```
- **Core Runtime (`crates/core/src/runtime.rs`):**
  - Validates provider exists and is enabled, resolves capabilities (`supports_extended_samplers`), builds the `ChatRequest` using `system_prompt` + `history` + effective `SamplingParams` (precedence: conversation override → per-model user settings → app defaults), acquires per-provider load/inference serialization (`ModelLoadPolicy`), registers an active stream under `conversation_id` (so `CancelGeneration { conversation_id }` works identically), streams deltas through the ordered coalescer using the UI-provided `assistant_message_id`, and emits `GenerationStarted` → `StreamDelta` → `GenerationCompleted` / `GenerationStopped` / `GenerationFailed` + `GenerationStatsUpdated`.
  - Never touches `conversation_repo`.
- **UI (`crates/ui-egui/src/state.rs`, `chat_view.rs`):**
  - `ActiveChatState::ephemeral: bool` + fresh synthetic `ConversationId` created in memory when entering Temporary Chat (`Ctrl+Shift+N`, Sidebar `Temporary Chat`, or composer toggle on empty screen), plus `ephemeral_stream_ids: HashSet<ConversationId>` tracked in `UiViewState` so ephemeral stream events NEVER hijack `quick_stream` even if the user discards/switches away mid-stream.
  - On submit, UI appends both the user message and the streaming assistant placeholder (`assistant_message_id`) directly into `active_chat.messages` before dispatching `SendEphemeralMessage`, ensuring `GenerationStarted` and streaming deltas fold immediately without needing `MessagePersisted`.
  - Displays a clear banner badge (`Temporary Chat · Not saved to disk or search`) and a `Discard` / `New Chat` exit path; never appears in Sidebar **Chats** list.
  - Ephemeral-safe actions: `Params` and model selection update in-memory `active_chat` state directly (zero SQLite `UpdateConversationConfig` commands), `Regenerate` trims the last assistant turn and re-dispatches `SendEphemeralMessage`, and persisted-only actions (`Edit`, `Delete`, `Continue`, `Rename`) are omitted/disabled in ephemeral mode. If the user discards an active ephemeral chat, UI dispatches `CancelGeneration` and clears it cleanly.

---

## 4. Variable-Height Message Virtualization (`VirtualMessageList`)

File: `crates/ui-egui/src/virtual_list.rs`

### 4.1 Design
- Replaces the `for idx in 0..msg_count` eager loop in `crates/ui-egui/src/chat_view.rs` with `ScrollArea::vertical().show_viewport(ui, |ui, viewport| { ... })`.
- `VirtualMessageListCache` (owned inside `UiViewState` or alongside `MarkdownBlockCache`):
  - Tracks cache key `(Option<ConversationId>, width_bucket_px: u32, font_scale_centis: u32, dark_mode: bool)`. When width bucket (quantized to `4 px`), font scale, theme, or conversation changes, clears measured heights cleanly.
  - Stores per-message `(content_revision: u64, reasoning_expanded: bool, editing: bool, has_branch_bar: bool, measured_height: f32)` keyed by `MessageId`.
  - When a message has no valid cached measurement for its current key/state, uses a deterministic fast estimator `estimate_message_height(msg, wrap_width, font_scale)` based on character/line count, code fences, and action-row chrome so scrollbar proportions remain smooth even on first open of a 1,000-message thread.
  - Builds cumulative Y offsets (`offsets: Vec<f32>`) in O(N) pure float addition (`~2 µs` for 1,000 messages) and binary-searches `[first_idx, last_idx]` intersecting `[viewport.min.y - overscan_px, viewport.max.y + overscan_px]` (`overscan_items = 2`).
  - Always ensures the currently-edited message (if any) and, when `sticky_scroll` is active, the trailing message remain measured accurately.
  - Renders:
    1. Exact top spacer (`if top_spacer > 0.0 { ui.add_space(top_spacer); }` — avoiding `ui.allocate_space` which adds `item_spacing.y` even at `0.0`), with `viewport.min.y` / `viewport.max.y` offset accurately by the `14.0` top margin.
    2. Only messages in `first_idx..=last_idx`, recording `y0 = ui.cursor().top()` and `y1 = ui.cursor().top()` after each item + spacing, storing `measured = (y1 - y0).max(24.0)` back into the cache.
    3. Exact bottom spacer (`if bottom_spacer > 0.0 { ui.add_space(bottom_spacer); }`).
  - **Scroll stability:** on `pending_scroll_to_bottom` (initial 1,000-msg load or `"Jump to latest"` click), snap scroll cleanly without animation (`vertical_scroll_offset(f32::INFINITY)` / `stick_to_bottom(true)`), and gate `dragged_up` disengagement on actual user pointer/wheel/scrollbar/keyboard interaction so height refinement above the viewport never falsely detaches sticky scroll or causes idle repaint oscillation.

### 4.2 Acceptance Targets
- On a 1,000-message conversation (50% Markdown + Rust fenced code blocks):
  - Visible rendered item count per frame is bounded (`<= 25` items at `1200×800`), NOT `1,000`.
  - Headless `--release` streaming frame latency: `p95 < 8 ms`, `p99 < 16 ms`.
  - Zero continuous idle repaints after scroll settles.

---

## 5. Shell Redesign, Keyboard Ergonomics & Accessibility

### 5.1 Sidebar (`crates/ui-egui/src/sidebar.rs`)
- Clean top row: `Kestrel` title + borderless vector `SidebarToggle` icon button (`Collapse sidebar`, tooltip `Collapse sidebar (Ctrl+B)`).
- Left-aligned borderless ghost navigation rows (`Button::new((icon, label)).shortcut_text(...)`):
  1. `New Chat` (`Ctrl+N`) — starts a fresh persisted draft (`ActiveView::Home`, non-ephemeral).
  2. `Temporary Chat` (`Ctrl+Shift+N`) — starts a fresh memory-only chat.
  3. `Search` (`Ctrl+K`) — opens the FTS5 Quick Search modal.
  4. `Models` — opens Models hub.
  5. `Providers` — opens Providers view.
  6. `Settings` (`Ctrl+,`) — opens last active Settings tab.
- `Chats` section header (subtle `Small` `text_muted`) followed by scrollable conversation rows:
  - Default row shows crisp single-line truncated title (plus subtle streaming indicator when active).
  - Compact `Edit` and `Del` actions reveal cleanly when the row is hovered, selected, or focused via keyboard (plus keyboard Tab access when active) so the sidebar stays serene like the reference without sacrificing keyboard or AccessKit usability.
- Bottom provider status pill preserved (dot + `Lemonade: Connected (N loaded) · +M remote` + click to open Providers).

### 5.2 Empty / Home Canvas & Unified Composer (`crates/ui-egui/src/chat_view.rs`)
- Top bar on empty/home canvas:
  - Left: Expand Sidebar button (only when sidebar is collapsed) + lightweight floating **Model Selector Pill** (`[● <active model> ↕]`) matching the reference layout.
  - Right: subtle **Temporary** status pill when in temporary chat mode.
- Center canvas:
  - Generous vertical breathing room on desktop viewports (gracefully compact on `320×240`).
  - Crisp heading: `"How can I help you today?"` (or `"Temporary Chat"` + 1-line zero-disk subtitle when ephemeral).
  - Single unified **rounded composer card** (`18 px` radius, `bg_elevated`, subtle 1 px hairline border):
    - Borderless multiline `TextEdit` (`hint_text("Ask Kestrel… (Enter sends, Shift+Enter inserts newline)")`).
    - Bottom action bar inside card:
      - Left: compact **Params** icon button (`Icon::Sliders`, tooltip `"System prompt and sampling parameters"`) and, on empty chat before first message, **Temporary** toggle pill (`Icon::TemporaryChat`).
      - Right: circular accent **Send** button (`Icon::SendArrow`, label `"Send"`) or circular destructive **Stop** button (`Icon::StopSquare`, label `"Stop"`) while streaming.
  - When no models are installed, show the actionable inline guidance (`"No installed models available yet."` + `Open Providers` button).
  - On active conversation view: clean header with editable title, floating model selector pill, `Params` toggle, and **Temporary** badge (when ephemeral) instead of title rename.
  - On any message with `branch_siblings`: compact `< 1 / 2 >` switcher inline in the message action bar with accessible labels `"Previous version"` / `"Next version"`, disabled cleanly while streaming or at bounds.

### 5.3 Global Shortcuts, UI Zoom, Prompt Recall & Shortcuts Tab (`app.rs`, `state.rs`)
- **Unified UI Zoom & Shortcut Ordering:**
  - `options.zoom_with_keyboard = false` (already set in `theme.rs`) keeps `AppSettings.font_scale` as the single persisted source of truth; handle `Ctrl++` (matching both `Key::Equals` and `Key::Plus`), `Ctrl+-` (`Key::Minus`), and `Ctrl+0` (`Key::Num0`) via `state.set_font_scale(...)` (`0.10` steps clamped to `0.85×..=1.60×`, `Ctrl+0` resets to `1.00×`).
  - Check `Ctrl+Shift+N` (`Temporary Chat`) **before** `Ctrl+N` (`New Chat`) because `egui`'s `Modifiers::matches_logically` allows extra `Shift` to match `Ctrl+N` if checked first. Preserve `begin_new_chat`'s existing `CreateConversation` behavior so existing `chat_ui` tests remain intact, and update the 3 intentionally changed sidebar/home label assertions in `shell_behavior.rs` alongside the redesign.
- **Composer `ArrowUp` Prompt Recall:**
  - When the composer `TextEdit` has focus, its text buffer is empty, and IME composition is inactive, pressing `Key::ArrowUp` populates `composer_draft` with the last user message in the active thread (or `last_submitted_prompt` if on an empty chat).
- **`SettingsTab::Shortcuts`:**
  - Added alongside `General`, `Appearance`, `Inference`, `Hardware`.
  - Renders a clean two-column keyboard reference table grouped by *Navigation*, *Chat & Composer*, and *View & Zoom*, using `ctx.format_shortcut(...)` / platform-appropriate modifiers (`Ctrl` on Linux/Windows, `Cmd` on macOS).
- **Escape Cascade (`app.rs`):**
  1. Close Quick Search modal (`Ctrl+K`)
  2. Close Confirmation modal
  3. Cancel inline message edit or sidebar/header rename
  4. Close `Params` or `Model Options` drawer
  5. Cancel active generation stream

---

## 6. Testing, Benchmarks & Verification Strategy

1. **Storage Tests (`crates/storage/tests/storage_integration.rs`):**
   - `list_branch_siblings` returns exact deterministic sibling order for root user edits and assistant regenerations.
   - `switch_active_branch` walks to the latest descendant leaf and persists `active_leaf_message_id`.
   - 10,000-message FTS5 `search_fts` latency check (`< 20 ms` target measured in `--release`).
2. **Core Tests (`crates/core/tests/m6_search_branching_ephemeral.rs`):**
   - `SearchConversations` empty-query short-circuit, FTS5 hit forwarding, and error propagation.
   - `SwitchMessageBranch` reloads alternate branch + `branch_siblings`, and rejects switches during active streaming.
   - `SendEphemeralMessage` streams end-to-end with cancellation and capability filtering while performing **0** repository writes.
3. **UI Tests (`crates/ui-egui/tests/m6_ux_virtualization_ui.rs` + existing suites updated cleanly):**
   - Bundled modern fonts install idempotently without panic.
   - Paleta 2 WCAG 2.2 AA contrast assertions pass in both Dark and Light modes.
   - `VirtualMessageList` on a **1,000-message** thread renders only the visible slice (`<< 1,000`), scrolls smoothly, and settles with zero idle repaints.
   - Quick Search (`Ctrl+K`) opens, filters via FTS5 `SearchResults`, navigates via `ArrowUp`/`ArrowDown`/`Enter`, closes on `Esc`.
   - Message branching `< 1/2 >` dispatches `SwitchMessageBranch` and updates active index.
   - Temporary Chat dispatches `SendEphemeralMessage` (never `SendMessage`), renders zero-disk badge, and stays out of Sidebar `Chats`.
   - `Ctrl++` / `Ctrl+-` / `Ctrl+0` zoom, `ArrowUp` prompt recall, `Settings → Shortcuts` tab, and `320×240` @ `1.50×` zoom settle with zero idle repaints.
4. **End-to-End & Release Benchmarks (`apps/desktop/tests/m6_end_to_end.rs` + `docs/benchmarks/baseline.md`):**
   - Full E2E test with real SQLite + mock provider verifying temporary chat leaves **0 rows** in `conversations`, `messages`, and `search_fts`.
   - Headless `--release` benchmark measuring:
     - 1,000-message conversation load + virtualized streaming `p50`/`p95`/`p99`
     - 10,000-message FTS5 `search_fts` latency
   - Live Lemonade integration test (`LEMONADE_TEST_URL=http://127.0.0.1:13305`) + host Wayland visual verification (Dark & Light screenshots, fractional scaling, clipboard, IME, shortcuts, zoom).

---

## 7. Implementation Slices (5 Ordered Tasks)

1. **Task 1 — Core & Storage M6 Plumbing (`kestrel-core` + `kestrel-storage`):** `MessageBranchInfo`, `list_branch_siblings`, `switch_active_branch`, `SwitchMessageBranch`, `SearchConversations`/`SearchResults`, `SendEphemeralMessage` + full core & storage tests.
2. **Task 2 — Modern Bundled Fonts, Vector Icons & Cool Slate/Cyan Palette (`kestrel-ui`):** Bundle OFL fonts + `install_fonts`, create `icons.rs`, update `theme.rs` to Paleta 2 (Dark + Light WCAG AA), verify all existing theme tests.
3. **Task 3 — Reference-Inspired Shell Redesign, Shortcuts Tab, Zoom & Prompt Recall (`kestrel-ui`):** Redesign `sidebar.rs` and `chat_view.rs` empty/composer/header following `interface-design-guidelines` + reference image, wire `Ctrl++`/`-`/`0`, `Ctrl+Shift+N`, `ArrowUp` recall, and `SettingsTab::Shortcuts`.
4. **Task 4 — `VirtualMessageList`, Quick Search Modal (`Ctrl+K`), Branch Switcher `< 1/2 >` & Temporary Chat UI (`kestrel-ui`):** Implement `virtual_list.rs` + `search_modal.rs`, wire `< 1/2 >` and Temporary Chat UI, and add comprehensive `m6_ux_virtualization_ui.rs` test suite.
5. **Task 5 — Desktop E2E Tests, `--release` 1,000-Msg & 10,000-Msg FTS5 Benchmarks & Docs (`kestrel-desktop` + `docs/benchmarks/baseline.md`):** Add `apps/desktop/tests/m6_end_to_end.rs`, run `--release` benchmarks, update `docs/benchmarks/baseline.md`, and complete whole-branch review.
