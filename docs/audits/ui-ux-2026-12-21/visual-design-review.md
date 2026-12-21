# Visual Design Review

## 1. Visual Hierarchy & Density
- **Overall:** Calm, restrained desktop aesthetic inspired by ChatGPT/Claude with local-first utility. Reading width (`Comfortable` / `Wide`), sidebar contrast, and elevated composer focus cleanly prioritize the conversation.
- **Density assessment:** Appropriate for a technical desktop AI client. `Simple Mode` keeps the sidebar uncluttered; `Advanced Mode` reveals `Library` and diagnostics cleanly.
- **Issues observed:**
  - Historical `Background Jobs (1)` pill remains in the footer with zero running jobs (`F-05`).
  - Deep Research `Open report` renders raw unformatted Markdown (`F-14`).

## 2. Typography
- **Font stack:** `Inter 4.001` multi-weight (`fastframe-fonts`) + `JetBrains Mono` strictly for code/SQL/commands (`theme.rs:27-30`). Base body size `15.0 pt`, configurable scale `0.85–1.60` (`>= 150%` zoom).
- **Quality:** Strong weight hierarchy and readability. Off-thread colour emoji (`fastframe-emoji`) avoids monochrome fallback glyphs.
- **Issue observed:** Mixed EN/PT copy in `Learn` breaks lexical consistency (`F-02`).

## 3. Color & Contrast
- **Palettes:** `Graphite Dark` (`bg_canvas #16181D`, `bg_sidebar #111317`, `bg_elevated #1E2128`) and `Paper Light` (`bg_canvas #FAFAFB`, `bg_sidebar #F2F4F7`, `bg_elevated #FFFFFF`) with WCAG 2.2 AA contrast verified in `shell_behavior.rs`.
- **Issue observed:**
  - 16 inline `Color32::from_rgba_unmultiplied` calls outside `theme.rs` (`F-07`).
  - Custom hex accent contrast used as link/text color on `bg_canvas` needs edge-case validation (`F-16`).

## 4. Spacing, Alignment & Composition
- **Strengths:** Consistent card padding, single-row `Projects` cards, unified `26 px` row buttons in `Models`, anchored approval popover above composer, zero layout shift on message hover strip.
- **Issues observed:**
  - Midpoint `·` metadata chains remain in 8 files (`F-11`), wrapping unevenly on narrow panes.

## 5. Product Identity & Consistency
- **Identity:** Cohesive, calm, local-first Graphite/Paper identity — **should be preserved**, not replaced.
- **Inconsistency (not intentional variation):** 22 modules still mix raw `egui::Button::new` alongside `fastframe_ui::Button` (`F-08`), and `Tools` appears in two separate layouts (`F-03`).
