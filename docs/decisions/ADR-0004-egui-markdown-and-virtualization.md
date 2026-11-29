# ADR-0004: Event-Driven egui Repaint, Incremental Block-Cached Markdown, Virtualization & AccessKit

- **Status:** Accepted *(Revised post-M0 architectural review)*
- **Date:** 2026-11-29

## Context

Kestrel's primary motivation is eliminating the sluggishness and high resource overhead of web-based AI clients. Because `egui` is an immediate-mode GUI, naïve rendering—re-parsing entire Markdown messages per token during streaming, running `syntect` every frame, laying out 500+ off-screen messages, or spinning in continuous repaint mode—quickly degrades frame times and burns idle CPU. Accessibility and native Wayland ergonomics must also be planned from the start rather than bolted on at the end.

## Decision

Enforce five UI architecture invariants in `kestrel-ui`:
1. **Strictly event-driven repaint:** Never run continuous repaint loops. `kestrel-core` triggers `egui::Context::request_repaint()` only when user input occurs, a coalesced `StreamDelta` batch flushes (≤60 Hz), or a mandatory `ControlEvent` arrives.
2. **Incremental per-block Markdown cache:** Parse Markdown into cached top-level blocks (`Vec<CachedBlock>`) keyed by `(MessageId, content_revision)` with cached `syntect` `LayoutJob`s for code blocks.
   - Historical messages never re-parse or re-highlight unless theme, font scale, or wrap width changes.
   - During streaming, **completed top-level blocks are frozen** and incoming token deltas re-parse **only the trailing active block**, avoiding `O(N)` full-message re-parsing per token.
3. **Variable-height viewport virtualization:** Track measured per-message heights and lay out/paint only messages intersecting the visible viewport (+ overscan buffer).
4. **AccessKit from the foundation:** Keep `egui`/`eframe` AccessKit integration enabled from M1, assigning clear semantic roles, labels, and keyboard focus order as views are built (not deferred as a purely visual late pass).
5. **Explicit Wayland verification:** Treat Linux/Wayland behavior (fractional scaling, interactive resize, clipboard, IME, keyboard shortcuts) as an explicit test checklist in M1/M3/M6.

## Consequences

- **Positive:**
  - Keeps streaming frame latency stable even on multi-kilobyte code-heavy assistant responses and long histories.
  - Near-zero idle CPU and accessible keyboard/screen-reader semantics out of the box.
- **Negative / Trade-offs:**
  - Incremental block boundary detection requires careful unit testing for edge cases (unclosed fenced code blocks, nested lists, tables streaming row-by-row, and cache invalidation on resize/theme change).
