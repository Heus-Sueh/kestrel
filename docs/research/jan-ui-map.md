# M0 Research: UI & Navigation Map and Native Design System

**Date:** 2026-11-29  
**Reference:** Observable UX verified in `/home/heus/Work/jan` (adapted to Kestrel's focused scope and native `egui`/`eframe` ergonomics).  
**Identity Rule:** Independent visual identity — no Jan branding, logos, or copied assets.

---

## 1. Application Navigation Architecture

Kestrel uses a single native desktop window with a **collapsible/resizable left navigation rail & conversation sidebar** and a **primary workspace pane**. Unlike Jan's multi-window Tauri architecture (which opens separate WebViews for `/system-monitor` and `/logs`), Kestrel keeps all views inside one lightweight native window to avoid duplicating GPU contexts and RAM.

### Top-Level Views

| View | Shortcut | Purpose |
|---|---|---|
| **Chat (Empty / Active Thread)** | `Ctrl+N` (New Chat) | Primary workspace: conversation header, virtualized message stream, composer, model picker, parameter drawer. |
| **Models (Lemonade Hub)** | Sidebar nav | Installed & available Lemonade models, download queue/progress, Load/Unload controls, per-model `llama.cpp` configuration sheet. |
| **Providers** | Sidebar nav / Settings | Lemonade server connection & health panel + generic OpenAI-compatible provider CRUD and connection testing. |
| **Settings** | `Ctrl+,` | Tabbed/side-nav settings workspace: General, Appearance, Inference, Providers, Storage, Hardware, Shortcuts, Advanced. |

### Global Overlays (Modal / Popover)
- **Quick Search (`Ctrl+K`)**: Fuzzy search over conversations + quick actions (*New Chat*, *Switch Model*, *Open Settings*).
- **Download Queue Popover**: Compact progress badge in sidebar header (visible only while downloads are active) with per-model progress bar and Cancel control.
- **Confirmation / Error Dialogs**: Destructive actions (Delete Conversation, Delete Model, Reset Settings) and actionable diagnostics modals (Lemonade offline, OOM/context limit, connection failure).

---

## 2. Screen Layouts (Text Wireframes)

### 2.1 Primary Chat Screen

```text
┌──────────────────────────┬───────────────────────────────────────────────────────────┐
│ [≡] Kestrel   [↓ 42%]    │  Thread Title [✎]        [● Lemonade: Qwen3-8B ▾]  [⚙]   │
│ ──────────────────────── ├───────────────────────────────────────────────────────────┤
│ [+ New Chat     Ctrl+N ] │                                                           │
│ [⌕ Search       Ctrl+K ] │   ┌───────────────────────────────────────────────────┐   │
│ [◈ Models              ] │   │ You                                     11:42     │   │
│ [⚡ Providers           ] │   │ Explain Vulkan vs ROCm for llama.cpp on RDNA3.    │   │
│ [⚙ Settings     Ctrl+, ] │   └───────────────────────────────────────────────────┘   │
│ ──────────────────────── │                                                           │
│ CONVERSATIONS            │   Assistant · Qwen3-8B                                    │
│ ▸ [●] RDNA3 Vulkan vs…   │   ▸ Thought for 2.4s (click to expand)                    │
│   [ ] Rust egui perf     │   Both **Vulkan** and **ROCm** accelerate inference…      │
│   [ ] SQLite WAL notes   │   ┌─ bash ─────────────────────────────── [Copy] ────┐    │
│   [⟳] Streaming chat…    │   │ lemonade-server serve --llamacpp rocm            │    │
│                          │   └──────────────────────────────────────────────────┘    │
│                          │   [Copy] [Regenerate] [Edit] [Delete]   48.2 tok/s · 312t │
│                          │                                                           │
│                          ├───────────────────────────────────────────────────────────┤
│                          │ [System prompt: Default ▾] [Params ▾]    Ctx: 1.2k / 8k   │
│                          │ ┌───────────────────────────────────────────────┬───────┐ │
│                          │ │ Type a message... (Shift+Enter for newline)   │ Send  │ │
│                          │ │                                               │ (Stop)│ │
│ ──────────────────────── │ └───────────────────────────────────────────────┴───────┘ │
│ ● Lemonade: Connected    │                                                           │
└──────────────────────────┴───────────────────────────────────────────────────────────┘
```

*Key UX details informed by Jan:*
- Active streaming conversations show a subtle animated indicator (`[⟳]`) in the sidebar so switching threads never hides ongoing work.
- Sticky auto-scroll: follows new tokens while anchored at bottom; detaches immediately when the user scrolls up and displays a floating **"Jump to latest ↓"** button.
- Bottom-left sidebar status pill shows live primary provider connectivity (`Connected` / `Offline` / `Loading model…`) and jumps straight to Providers on click.

### 2.2 Models Screen (Lemonade Management)

```text
┌──────────────────────────┬───────────────────────────────────────────────────────────┐
│ (Sidebar)                │  Models · Lemonade (127.0.0.1:13305)        [↻ Refresh]   │
│                          │  [Search models...            ] [All | Installed | Loaded] │
│                          ├───────────────────────────────────────────────────────────┤
│                          │  LOADED (1)                                               │
│                          │  ┌─────────────────────────────────────────────────────┐  │
│                          │  │ Qwen3-8B-GGUF   [llamacpp · rocm · GPU0]   4.9 GB   │  │
│                          │  │ ctx: 8192 · status: Loaded   [Configure] [Unload]   │  │
│                          │  └─────────────────────────────────────────────────────┘  │
│                          │                                                           │
│                          │  INSTALLED (2)                                            │
│                          │  ┌─────────────────────────────────────────────────────┐  │
│                          │  │ Llama-3.2-3B-GGUF   2.0 GB   [Load] [Config] [Del]  │  │
│                          │  └─────────────────────────────────────────────────────┘  │
│                          │                                                           │
│                          │  AVAILABLE TO DOWNLOAD                                    │
│                          │  ┌─────────────────────────────────────────────────────┐  │
│                          │  │ Gemma-3-12B-GGUF    7.3 GB   [████████░░ 78% Cancel]│  │
│                          │  └─────────────────────────────────────────────────────┘  │
└──────────────────────────┴───────────────────────────────────────────────────────────┘
```

*Key UX details:*
- When Lemonade is offline or not installed, the Models screen shows a clean **Empty / Setup Guidance** card explaining how to install and start `lemonade-server serve` (plus a **Test Connection** button and **Configure URL** link), rather than cryptic HTTP errors.
- Per-model **Configure** drawer exposes *only* options supported by the live Lemonade server's `/v1/system-info` (open server-reported backend IDs, `llamacpp_device`, `ctx_size`, custom `llamacpp_args`, and durable per-model sampling defaults). If the model is currently loaded, saving options surfaces a **Reload to apply** action.

### 2.3 Providers & Settings Screens

```text
┌──────────────────────────┬───────────────────────────────────────────────────────────┐
│ Settings                 │  Hardware & Inference Backends              [↻ Refresh]   │
│ ──────────────────────── ├───────────────────────────────────────────────────────────┤
│ ▸ General                │  Host: Linux x86_64 · i7-8700K (12 threads) · 16 GiB RAM  │
│   Appearance             │                                                           │
│   Inference Defaults     │  GPU (reported by Lemonade):                              │
│   Providers              │  • AMD Radeon RX 7600 (Navi 33) · VRAM: 3.1 / 8.0 GB      │
│   Storage                │    [████████░░░░░░░░░░░░] 39%                             │
│   Hardware               │                                                           │
│   Shortcuts              │  Available Backends (from /v1/system-info):               │
│   Advanced               │  • Vulkan  [Ready]     • ROCm  [Ready]     • CPU [Ready]  │
└──────────────────────────┴───────────────────────────────────────────────────────────┘
```

---

## 3. Interaction Specifications & Keyboard Navigation

### Keyboard Shortcuts

| Action | Shortcut | Scope |
|---|---|---|
| New Conversation | `Ctrl+N` (`Cmd+N` macOS) | Global |
| Quick Search | `Ctrl+K` (`Cmd+K` macOS) | Global |
| Toggle Sidebar | `Ctrl+B` (`Cmd+B` macOS) | Global |
| Open Settings | `Ctrl+,` (`Cmd+,` macOS) | Global |
| Send Message | `Enter` | Composer focused |
| Insert Newline | `Shift+Enter` | Composer focused |
| Stop Generation | `Esc` (while streaming & no modal open) | Chat view |
| Recall Previous Prompt | `ArrowUp` (when cursor at position 0 / empty) | Composer focused |
| Close Modal / Popover | `Esc` | Any overlay |
| UI Zoom In / Out / Reset | `Ctrl++` / `Ctrl+-` / `Ctrl+0` | Global |

### Focus & Accessibility Rules
- **AccessKit enabled from M1:** `egui`/`eframe` AccessKit semantic accessibility is planned from the start—every interactive control, message region, status indicator, and modal receives semantic labels, roles, and deterministic focus order (not deferred as a late visual-only pass).
- Opening a new chat immediately focuses the message composer.
- Opening Quick Search (`Ctrl+K`) focuses the search input; `ArrowUp`/`ArrowDown` move selection without requiring mouse interaction.
- All rendered message text and code blocks must support native text selection and clipboard copy (`egui` selectable labels / text buffers), explicitly verified on Linux/Wayland.
- Interactive buttons and status indicators use icon + text or descriptive tooltips (never color-only status).
- Minimum contrast targets WCAG AA (`≥ 4.5:1` for body text, `≥ 3:1` for large text and UI chrome) in both Dark and Light themes.

---

## 4. Explicit UI States Matrix

| Surface | Empty State | Loading State | Active / Streaming State | Error State |
|---|---|---|---|---|
| **Chat** | Centered prompt greeting, quick model check pill, focused composer. If no provider is reachable, inline setup banner linking to Providers. | Thread hydration skeleton (brief); model loading progress banner (`Loading <model>…`) before first token. | Incremental Markdown rendering, pulsing cursor/status, destructive **Stop** button (Send disabled in active thread until Stop/completion), sidebar spinner. | Inline error card attached to failed assistant turn (persisted in SQLite) with error category (Offline / Timeout / Context Limit / OOM / Auth), **Retry**, and **Copy Diagnostics**. |
| **Models** | No downloaded models → prompt to download from catalog or connect Lemonade. | Shimmer/spinner rows while fetching `/v1/models?show_all=true`. | Per-model progress bar (`MB / GB`, `%`) + Cancel during `/pull` (or `/v1/downloads*` where supported); spinner on Load/Unload button. | Offline guidance card with `lemonade-server serve` instructions; per-action toast + inline error on pull/load failure (plus restore-previous option on failed switch). |
| **Providers** | Default Lemonade entry always present; "Add OpenAI-compatible provider" CTA for remotes. | Spinner on **Test Connection** and **Refresh Models**. | Green dot + version + loaded model count for Lemonade; latency badge for remote providers. | Clear categorized error (`Connection refused`, `401 Unauthorized`, `Insecure HTTP blocked`, `Timeout`, `Invalid URL`) without exposing raw API keys. |
| **Hardware** | Lemonade offline → show local CPU/RAM fallback + note that GPU backend discovery requires Lemonade. | Single fetch on view open (`system-info` + `system-stats`). | Polls `/v1/system-stats` every 5s **only while Hardware view is actively visible** (stops immediately when leaving view). | Inline warning banner if telemetry endpoint is unsupported by current Lemonade version. |

---

## 5. Independent Native Design System (`kestrel-ui`)

Instead of emulating web CSS cards and heavy drop shadows, Kestrel uses a crisp, native-feeling `egui` design system:

### Typography
- **UI Sans:** Inter / system proportional font bundled cleanly via `egui::FontDefinitions` (`14 pt` base body, `12 pt` metadata/captions, `16–20 pt` section headings).
- **Code Mono:** JetBrains Mono / system monospace (`13 pt`) for fenced code blocks, inline code, and diagnostics.
- **User-configurable scaling:** `0.85×` to `1.4×` zoom persisted in settings.

### Spacing & Layout Tokens
- Base grid unit: `4 px` (`xs=4`, `sm=8`, `md=12`, `lg=16`, `xl=24`).
- Readable chat column max-width: `760 px` centered inside the chat pane so wide monitors don't produce unreadable 200-character lines.
- Default sidebar width: `260 px` (resizable `200–380 px`, collapsible to `0 px`).
- Uniform corner radii: `6 px` controls/inputs, `8 px` cards/code blocks, `12 px` dialogs.

### Color Palette Tokens (Dark Default + Light Theme)
- **Surfaces:** `bg_canvas` (main pane), `bg_sidebar` (subtle tonal separation), `bg_elevated` (cards/popovers/code blocks), `bg_input` (composer).
- **Text:** `text_primary`, `text_secondary` (timestamps/stats), `text_muted` (placeholders).
- **Semantic Accents:** `accent_primary` (user-selectable), `status_ok` (green — connected/loaded), `status_warn` (amber — loading/high context ≥85%), `status_error` (red — failed/offline/OOM).
- **Borders:** Subtle 1 px hairline dividers (`border_subtle`, `border_focus`) instead of expensive blur/shadow effects.

### Reusable Native Component Primitives
- `StatusBadge` (dot + label + tooltip)
- `ActionIconButton` (hover highlight + tooltip + keyboard focus ring)
- `CodeBlockWidget` (language tag + syntax-highlighted cached `LayoutJob` + Copy button)
- `CollapsibleSection` (used for Reasoning/Thinking blocks and Advanced Settings)
- `ConfirmModal` (standard keyboard-accessible confirmation dialog)
- `VirtualMessageList` (variable-height virtualized conversation viewport)
