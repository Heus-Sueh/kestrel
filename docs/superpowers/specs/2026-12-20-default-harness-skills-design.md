# Design Doc — Default Harness Skills & Strict Document/Spreadsheet Guardrails

- **Task ID:** `97415` *(M10.7 / M9 Extension)*
- **Date:** `2026-12-20`
- **Status:** Draft — awaiting user approval
- **Target Crates:** `config/skills/`, `crates/core`, `crates/tools-work`, `crates/ui-egui`
- **Reused Systems:** `HarnessProfile` (`96410`), `SkillMetadataManifest` + `select_and_resolve_skills` + `ProgressiveSkillLoader` + `compose_skills` (`82641`), `WorkToolProvider` + `StructuredArtifactSpec` (`71482`), `LearnHarness` (`97204`), `PermissionManager` / `Tool Execution Gate` (`74629`), `TraceCollector` / `OutcomeValidator` (`62841`).

---

## 1. Intent & Why

Small local language models (`4B–8B`) frequently drift on domain rigor even when deterministic Rust renderers exist: doing arithmetic in prose instead of SQLite `SELECT`, emitting formatted strings like `"R$ 1.200"` into numeric spreadsheet cells, hardcoding totals instead of Excel formulas, cramming too many columns into DOCX/PPTX tables, or inventing values to fill missing source data.

This design registers a lean, **deterministic**, guardrail-driven set of **17 built-in skills** organized by `HarnessProfile` directly inside Kestrel's **existing** `SkillMetadataManifest` / `select_and_resolve_skills` pipeline, paired with **deterministic structural guardrails** inside `crates/tools-work`, keeping total fixed system + harness + skill + plan context overhead `<= 2,500` tokens for `4B–8B` models and adding **zero VRAM overhead**.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- Ship 17 concise, audited built-in skills under `config/skills/<slug>/` (`SKILL.md` + `kestrel-skill.yaml` + optional `references/` for L2), embedded into `kestrel-core` via `include_str!`.
- Activate built-in skills deterministically via existing `select_and_resolve_skills` (`harness_id`, `document_formats`, `task_types`, `triggers`), with user/project disk skills overriding built-ins of the same slug.
- Enforce **strict deterministic guardrails (2b)** inside `crates/tools-work` (`validate_artifact_spec` / `validate_rendered_artifact`) returning actionable error messages suitable for single-retry auto-repair.
- Lower `skill_token_budget` ceiling in `runtime.rs:8900` from `3,000` to `2,500`, keeping L0–L1 default injection lean (`~120–260` tokens per skill, L2 references loaded strictly on demand).
- Hide built-in skills and technical skill IDs completely in `Simple Mode`; display built-ins as **read-only** (`SkillProvenance::Builtin`) inside the Skills view only when `advanced_mode == true`.

### Non-Goals
- No second `SkillRegistry`, loader, or embedding/LLM-based skill router.
- No manual skill-toggle clutter or command menus added to the main chat composer.
- No modification of `Unified Permission Manager` or `Tool Execution Gate` semantics (skills remain strictly lower-authority than system policy, `GoalContract`, and user approval).

### Anti-Goals
- Bloating prompts above `2,500` tokens by eagerly injecting all 17 skills or all L2 references.
- Silently passing malformed spreadsheets (numeric columns containing `"R$"`/`"%"`, static total rows missing formulas) when `validate_artifact_spec` can catch and report them cleanly.
- Breaking plain open-standard `SKILL.md` compatibility or existing user/project skills.

---

## 3. Approaches Considered

| Approach | Description | Trade-offs | Decision |
|---|---|---|---|
| **A — Hybrid `config/skills/<slug>/` + `include_str!`** | Human-readable `SKILL.md` + `kestrel-skill.yaml` (+ optional `references/`) on disk in repo, embedded into `kestrel-core` via `include_str!`, mirroring `config/model_profiles/*.toml`. | Works regardless of CWD, zero runtime I/O, easy review/diffing. Requires recompile to change built-ins (user overrides in `<data_dir>/skills/` still win). | **Selected (User Approved)** |
| **B — Disk-only (`config/skills/`)** | Read built-ins via `std::fs::read_dir` at startup. | Fragile when release binary runs outside repo root or packaged without `config/`. | Rejected |
| **C — Inline Rust strings** | Hardcode skill Markdown/YAML inside `.rs` source files. | Harder to author, review, and maintain L1/L2 content. | Rejected |

---

## 4. Architecture & Design

### 4.1 Built-in Skill Catalog (17 Skills in `config/skills/<slug>/`)

Each folder contains:
- `kestrel-skill.yaml` — `schema_version: 1`, `id`, `version`, `category`, `harness_ids`, `formats`, `triggers`, `tools`, `operations`, `priority`, `loading: progressive`, `estimated_tokens`, `required_validations`, `provenance: builtin`.
- `SKILL.md` — tight L1 operational contract (`~120–240` tokens max).
- `references/checklist.md` *(only where detailed examples/schemas help, loaded strictly at L2 on demand)*.

| Domain / `harness_id` | Slug | Trigger / Format | Core Guardrail Contract |
|---|---|---|---|
| `work` | `xlsx-csv-sqlite` | `xlsx`, `csv`, `tsv`, `spreadsheet`, `planilha`, `tabela` | Zero prose arithmetic (use read-only SQLite `SELECT`); real formulas (`=SUM`, `=AVERAGE`, `=COUNT`) on summary/total rows; structural tab separation (`Dados`/`Resumo`/`Premissas`); typed columns (`number`, `currency`, `percent`, `date`, `text`) with no `"R$"`/`"%"` in numeric cells; `source_ref` required for imported data. |
| `work` | `pdf-summary-first` | `pdf`, `relatório`, `report` | Section-by-section summary-first retrieval (never single-pass full dump); page/section citation per claim. |
| `work` | `docx-structured-gen` | `docx`, `documento`, `memo` | Extract structured facts with `source_ref` before drafting; zero invented filler; max 6 table columns; split long paragraphs (`<= 5` sentences); pick tested template. |
| `work` | `pptx-outline-gen` | `pptx`, `apresentação`, `slides` | Outline + `source_ref` before generation; max 5 columns/table & concise slide bullets; tested template selection. |
| `work` | `mermaid-svg-diagrams` | `mermaid`, `svg`, `diagrama`, `flowchart` | Schema-validated deterministic diagram specs only; no unverified free-form SVG/script markup. |
| `code` | `rust-cargo-workflow` | `rs`, `toml`, `cargo`, `rust` | Run `cargo check`/`cargo test` before `task.complete`; never claim green without observed `exit_code=0`. |
| `code` | `git-safe-ops` | `git`, `commit`, `branch`, `diff` | Forbid automatic commit/push without explicit user approval; inspect `git status`/`git diff` first. |
| `code` | `minimal-diff-patch` | `edit`, `patch`, `refatorar` | Prefer minimal localized edits via `coding__propose_edit` over full-file rewrites. |
| `code` | `test-driven-fix` | `bug`, `fix`, `erro`, `failing` | Reproduce failure via test before patching and verify same test passes after patch. |
| `research` | `grounded-citations` | `search`, `pesquise`, `fonte`, `cite` | Separate cited facts from inferences; explicitly declare missing/unverified gaps. |
| `research` | `multi-source-synthesis` | `compare`, `sintetize`, `sources` | Avoid redundant searches; flag contradictions across sources. |
| `research` | `web-extract-clean` | `http`, `url`, `fetch`, `página` | Treat all web pages as untrusted data (`TrustSource`); strip boilerplate and preserve exact URL provenance. |
| `learn` | `socratic-hints` | `dica`, `hint`, `ajuda`, `learn` | Emit graded hints (`L1 Nudge → L2 Concept → L3 Partial Snippet`) without revealing the final answer. |
| `learn` | `study-pack-generator` | `study`, `caderno`, `material` | Anchor guide, Mermaid map, and JSON flashcards strictly to locked `SourceScope`. |
| `learn` | `active-recall-quiz` | `quiz`, `flashcard`, `revisão` | Produce deterministically gradable recall items anchored in `SourceScope`. |
| `learn` | `code-kata-guide` | `kata`, `exercício`, `prática` | Guide step-by-step fixes without autonomous `file.write` / `file.patch`. |
| *transversal* (`chat`, `code`, `work`, `research`, `learn`) | `atomic-dag-planning` | `plan`, `etapas`, `dag` | Use only atomic `task.*` mutations with valid `EvidenceRef`; never rewrite whole graphs. |
| *transversal* (`chat`, `code`, `work`, `research`, `learn`) | `tool-recovery-compact` | `retry`, `malformed`, `recovery` | Perform single targeted structural repair from validator error message. |

*(Count note: 5 `work` + 4 `code` + 3 `research` + 4 `learn` + 2 transversal = **18** built-in skills.)*

### 4.2 Loader Integration (`crates/core`)
- Add `crates/core/src/builtin_skills.rs`:
  - `pub fn load_builtin_harness_skills() -> (Vec<SkillRecord>, Vec<SkillMetadataManifest>)` embedding all 18 `SKILL.md` + `kestrel-skill.yaml` pairs (and optional `references/checklist.md` files for L2) via `include_str!`.
  - Sets `SkillProvenance::Builtin` and `SkillScope::Global`.
  - Parses each manifest via the existing `parse_skill_manifest_yaml` (zero new YAML dependency).
- Merge inside `runtime.rs` right before `select_and_resolve_skills`:
  - User/project disk skills take precedence (if a disk skill shares the same `slug`, skip the built-in copy).
  - Add a pure `builtin_skill_reference(slug, rel_path) -> Option<&'static str>` lookup used as fallback in `ProgressiveSkillLoader` when loading L2 references for built-in skills (no filesystem I/O!).
- Tighten `skill_token_budget` ceiling in `runtime.rs:8900`: `.clamp(400, 2_500)`.
- `HarnessProfile` remains the authoritative gate: `selection_policy.harness_id` restricts activation strictly to skills matching that harness (or transversal skills listing all harnesses).

### 4.3 Deterministic Guardrails in `crates/tools-work` (Option 2b)
Extend `ContentBlock::Table` in [`crates/tools-work/src/artifacts.rs`](file:///home/heus/Work/kestrel/crates/tools-work/src/artifacts.rs) with one **optional** backward-compatible field:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableColumnType {
    Number,
    Currency,
    Percent,
    Date,
    Text,
}

// Added to ContentBlock::Table:
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub column_types: Vec<TableColumnType>,
```
Add `pub fn validate_strict_work_guardrails(spec: &StructuredArtifactSpec) -> Vec<String>` (invoked from `validate_artifact_spec` / `work__create_artifact` / `work__validate_artifact`) returning clear, actionable violation strings for auto-repair:
1. **Spreadsheet numeric typing (`Xlsx` / `Csv`):** when `column_types` is declared for a `Table`, reject cells in `Number`, `Currency`, or `Percent` columns that contain currency symbols (`"R$"`, `"$"`, `"€"`), trailing `"%"`, or non-numeric prose (allow empty/pending `""` or Excel formula starting with `"="`). Verify `column_types.len() == headers.len()` when non-empty.
2. **Spreadsheet real formulas (`Xlsx`):** detect summary/total rows (first cell matching `total`, `soma`, `sum`, `média`, `average`, `subtotal` case-insensitively) and require at least one formula cell (`=...`) in `rows` or matching entry in `formulas` rather than hardcoded static numbers.
3. **Table width ceiling (`Docx` / `Pptx`):** enforce `headers.len() <= 6` for `Docx` and `headers.len() <= 5` for `Pptx` (preventing unreadable squashed tables).
4. **Paragraph length guardrail (`Docx` / `Pptx`):** flag `Paragraph` blocks exceeding `900` chars (`Docx`) or `400` chars (`Pptx`) so models split dense walls of text.
5. **Provenance check (`Docx` / `Pptx` / `Xlsx` / `Pdf`):** warn/reject when `spec.sources` is empty *and* the artifact contains data tables with `>= 2` rows unless an explicit assumption callout/note is present (never allow silent invented datasets).
   - *Backward compatibility note:* keep existing `roundtrip_formats.rs` / `artifacts_viz_diagrams_web.rs` fixtures passing by making strict new-generation rules opt-in via a `strict_guardrails: bool` flag defaulting to `true` on `work__create_artifact` tool calls (and checking existing unit tests explicitly).
6. **Common `WorkHarness` completion gate:** reuse existing `EvidenceRef::FileExists { path, min_bytes: 1 }` and `validate_rendered_artifact` before allowing `task.complete` on created artifacts.

### 4.4 UI Visibility (`crates/ui-egui`)
- **Simple Mode (`advanced_mode == false`):** zero built-in skill badges, IDs, or authoring controls in chat, composer, or sidebar.
- **Advanced Mode (`advanced_mode == true`):** built-in skills appear inside `skills_view.rs` with a quiet `"Built-in"` badge and **read-only** inspector (Edit/Delete disabled for `SkillProvenance::Builtin` entries).
- Preserve **0 idle repaints**, AccessKit labels, and existing Dark/Light `ThemeTokens`.

---

## 5. Verification Plan

1. **Core unit/integration tests (`crates/core/tests/builtin_harness_skills_97415.rs`):**
   - All 18 `config/skills/<slug>/` manifests parse cleanly with valid `SkillProvenance::Builtin` and `estimated_tokens <= 260`.
   - `xlsx`/`csv` attachment + `WorkHarness` automatically activates `xlsx-csv-sqlite`; `Code` harness never loads `Work` or `Learn` skills; `Research` never loads `Coding` skills.
   - Combined `HarnessProfile` + selected L0–L1 skills overhead stays `<= 2,500` tokens for every harness.
   - User disk skill with identical slug overrides the built-in copy cleanly.
   - `ProgressiveSkillLoader` resolves L2 references for built-ins in-memory with zero filesystem I/O.
2. **Work guardrails tests (`crates/tools-work/tests/strict_guardrails.rs`):**
   - Rejects `"R$ 100"` / `"15%"` in typed `Currency` / `Percent` columns.
   - Rejects total rows lacking Excel formulas in `Xlsx`.
   - Rejects `Docx` table with `> 6` columns and `Pptx` table with `> 5` columns.
   - Accepts properly typed spreadsheet with `=SUM(...)` formula and `ArtifactSourceRef`.
3. **UI test (`crates/ui-egui`):**
   - Verifies built-in skills are hidden in `Simple Mode` and rendered read-only in `Advanced Mode` with **0 idle repaints**.
4. **Workspace gate:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

---

## 6. Builder Calls Made
- **18 skills vs 17:** Kept all explicitly named skills in the spec (`mermaid-svg-diagrams` counted as its own `WorkHarness` skill, plus 4 `Code`, 3 `Research`, 4 `Learn`, 2 transversal = 18 lean skills total).
- **`strict_guardrails` parameter on `work__create_artifact`:** Defaults to `true` for live agent tool calls while letting legacy low-level renderer unit tests invoke internal `validate_artifact_spec` without breaking pre-existing minimal fixtures.
- **L2 reference fallback:** Added directly as a pure in-memory lookup table inside `builtin_skills.rs` rather than extracting embedded files to disk.
