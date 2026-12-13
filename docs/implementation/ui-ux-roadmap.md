# Kestrel UI/UX Roadmap

**Updated:** 2026-12-09  
**Status:** Living product roadmap; completed work is separated from planned work.  
**Related:** [Implementation roadmap](roadmap.md), [M10.5 user workflow](m10.5-user-experience.md), [Agent activity and files](m10.5-agent-activity-panel.md).

## Product direction

Kestrel is a native, local-first AI desktop app. The default experience should make chat, projects, assistants, skills, and agent work easy to understand without asking users to learn inference or agent terminology. Advanced controls remain available through progressive disclosure. This roadmap follows the engineering contract in `AGENTS.md`: event-driven UI, core-owned business logic, asynchronous I/O, AccessKit semantics, and evidence-backed changes.

## Shipped and present in the workspace

| Area | Current behavior |
|---|---|
| Chat | Persisted conversations, message actions, streaming/reasoning states, model selection, attachments, search, session tabs, and compact layouts. |
| Simple Mode | Saved assistant selection and `@skill` completion in chat; skill/assistant authoring stays in Advanced Mode. |
| Skills | Project/global discovery plus read-only discovery under `~/.agents/skills`; selected skills join the normal context pipeline. |
| Projects | Native folder chooser, folder-derived project defaults, project-scoped Coding Agent access, and file creation proposals that work outside Git repositories. |
| Agent actions | Ordered live tool statuses in chat and an on-demand Activity/Files panel; project files are read asynchronously and previewed read-only. |
| Approval and diffs | Explicit per-tool approval, safe-read-only preference for built-in project reads, staged diff review, and explicit apply/reject actions. |
| Context visibility | Advanced Context Inspector with per-category estimates, inclusion/pruning traces, remaining budget, and adaptive profile. |
| Accessibility and performance | AccessKit labels, keyboard navigation, scalable type, event-driven repainting, cached Markdown, and virtualized long lists. Automated color contrast checks cover the existing theme tokens. |

These entries describe implemented behavior, not a claim that every platform or live-provider acceptance check has been completed. See the implementation roadmap for milestone gates.

## Visual system and design rules

The current source of truth is `crates/ui-egui/src/theme.rs`. Use semantic `ThemeTokens`; do not add raw colors to individual views.

### Palette

| Token | Dark | Light | Use |
|---|---|---|---|
| Canvas | `#121212` | `#FFFFFF` | Main workspace background |
| Sidebar | `#171717` | `#F5F5F4` | Navigation and secondary surfaces |
| Elevated surface | `#1E1E1E` | `#FFFFFF` | Cards, dialogs, popovers |
| Input surface | `#181818` | `#F6F6F5` | Composer and editable controls |
| Primary text | `#F0F0F0` | `#171717` | Main content and headings |
| Secondary text | `#B0B0B0` | `#525252` | Descriptions and supporting labels |
| Muted text | `#9A9A9A` | `#666666` | Timestamps and low-priority metadata |
| Accent | `#B84E34` | `#B0442A` | Primary actions, focus, selected emphasis |
| Success | `#4ADE80` | `#137344` | Completed/safe status |
| Warning | `#F5B95E` | `#964A0C` | Approval and caution states |
| Error | `#F07878` | `#BA282E` | Failures and destructive consequences |
| Subtle border | `#2E2E2E` | `#E0E0DD` | Surface separation |
| Control border | `#707070` | `#8A8A88` | Input/control outlines |

The theme must keep text contrast at WCAG 2.2 AA for normal text and must not rely on color alone to communicate status. Status labels or icons accompany status colors.

### Typography, spacing, and shape

- Primary UI type: Inter via the existing Fastframe font setup; code and paths: JetBrains Mono.
- At 100% scale: body 15 pt, small 13 pt, button 14.5 pt, heading 20 pt, monospace 14 pt.
- Font and spacing scale together from 0.85× through 1.60×. Keep egui's global zoom at 1.0 so window geometry remains in logical pixels.
- Base component spacing is 8 logical points; button padding is 10 × 6 points. Use 4-point increments for tighter groupings and 12–16 points for section/card breathing room. Avoid one-off spacing values without a layout reason.
- Standard cards use 16-point internal padding and 12-point corners. Controls use 8-point corners; dialogs use 10–14-point corners according to hierarchy.
- Prefer alignment, whitespace, and typography over extra borders, shadows, gradients, or decorative containers.

### Interaction and feedback

- Every interactive element has a visible purpose, hover/focus/disabled state as appropriate, and a meaningful AccessKit label.
- Long operations expose progress and a clear terminal state. Distinguish queued, waiting for approval, running, completed, denied, canceled, and failed states.
- Keep the user's conversation context while opening secondary workspaces. Use the on-demand side panel for related tasks, not a second permanent navigation layer.
- Errors state what happened and the next useful action. Technical details belong behind an explicit diagnostics affordance.
- Use confirmation for consequential tool calls and writes. A proposed edit remains staged until the user applies it.
- Empty, loading, failure, no-project, and unsupported-file states are designed alongside the success state.

## Prioritized UI/UX work

### P0 — Context reliability and recoverable failure

**Current fix:** prompt budgeting now uses the effective context requested for the loaded local runtime, clamped to the model's advertised maximum. Short histories cannot bypass the absolute input budget: the assembler removes the oldest complete turns first and preserves the latest user request. If required instructions plus the current request still cannot fit, Kestrel stops before sending and gives a recovery action. The output allowance is sent explicitly as `max_tokens`, consistent with the reserved output budget. Regression tests cover a model that advertises 131,072 tokens but is loaded with 16,384 and the short-history budget bypass.

**Next work:**

1. **Tokenizer-aware accounting.** Add an optional per-model tokenizer/counting port when a compatible tokenizer is available. Keep a conservative deterministic fallback; include message framing, tool schemas, system/assistant/skill instructions, image inputs, extracted documents, and multimodal markers. No runtime model download and no provider or UI I/O in `kestrel-core`.
2. **Bounded overflow recovery.** On a typed context-limit response, distinguish it from auth, network, rate-limit, and memory errors. Before any output has streamed or any tool has run, rebuild with a smaller input budget and retry a small fixed number of times. Preserve the stored conversation, message IDs, attachments, and agent checkpoint semantics. Never replay after partial output or side effects; then show a friendly error with Retry and diagnostics.
3. **Context quality measures.** Extend deterministic fixtures with retained-fact recall, relevant-history precision, omitted critical instruction checks, and before/after compaction comparisons. Keep model-based evaluations separate, reproducible, and labeled by model/data version.

**Acceptance:** the request's estimated prompt plus explicit output reserve stays within the active runtime context; the stale-model-metadata regression passes; recoverable overflow retries only when side-effect free; non-context provider failures are never misclassified or retried as context failures; quality evaluations report actual scores and fixture versions.

### P1 — Chat clarity and agent work

- Refine live status phrasing so the current action is visible without duplicating full tool output.
- Add explicit cancellation feedback and recovery for interrupted generation, background jobs, and tool calls.
- Improve the Files panel's file-type support, preview limits, loading/empty/error states, and navigation affordances based on user testing.
- Add a compact, readable context-capacity hint only when it helps the user choose a next action; keep token accounting and diagnostics in Advanced Mode.
- Test approval dialogs, diff review, Activity/Files panel, and composer at 320×240, high font scale, keyboard-only, and screen-reader navigation.

### P2 — Workflow cohesion

- Reduce transitions among chat, project files, staged diffs, and background jobs while preserving explicit save/apply boundaries.
- Improve project onboarding, including a clear distinction between the selected folder, Kestrel project record, and Git repository.
- Add design and interaction checks to UI tests for state coverage, accessibility labels, no-idle-repaint behavior, and theme contrast.
- Collect opt-in usability evidence before changing navigation or visual density; do not infer product requirements from competitor screenshots alone.

## Guardrails

1. `kestrel-ui` renders view state and emits `AppCommand`s only. Core owns context decisions and persistence; adapters own filesystem, HTTP, provider/runtime, and dialog integration.
2. Never block the UI thread. Do not add I/O, tokenization, prompt assembly, SQL, or filesystem traversal to `egui::App::update()`.
3. Preserve event-driven repainting. No continuous repaint loop for progress; repaint only on input or a background state update.
4. Accessibility is a release condition: AccessKit names, keyboard reachability, visible focus, scalable text, readable contrast, and non-color-only status.
5. No decorative controls or fake progress. Buttons, retry actions, diagnostics, and status indicators must be connected to real state transitions.
6. Protect conversation integrity. Never silently discard the newest user message, system instructions, tool results, or partial agent work to make a prompt fit. Any compaction/pruning must be reported in the context trace and preserve the persisted transcript.
7. Retry only typed, retryable failures. Do not repeat tool execution, commits, staged edits, or requests after partial streamed output.
8. Avoid new dependencies unless a concrete accuracy, build, or maintenance benefit is measured and recorded in `docs/architecture/overview.md`.
9. Measure before claiming performance or quality gains. Record baselines, thresholds, fixture/model versions, and skipped environment-gated tests.

## Verification checklist for future UI changes

- Primary workflow succeeds from a clean state and from populated state.
- Empty, loading, disabled, success, cancellation, and failure states are covered.
- Keyboard/accessibility labels and focus order remain usable.
- Compact viewport and 150–160% font scale do not hide actions or trap scrolling.
- Theme tokens preserve contrast in Dark and Light palettes.
- UI idle frames request no repaint; long content remains virtualized/cached.
- Core tests cover state transitions and safety; UI tests cover rendered feedback and emitted commands.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass; live Lemonade tests are reported separately when gated.
