# Default Harness Skills & Strict Document/Spreadsheet Guardrails Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship 18 deterministic, guardrail-driven built-in harness skills embedded from `config/skills/<slug>/` into Kestrel's existing `SkillRegistry` pipeline, enforce deterministic spreadsheet/document guardrails in `crates/tools-work`, cap `skill_token_budget` at `<= 2,500`, and keep built-ins hidden in `Simple Mode` / read-only in `Advanced Mode`.

**Architecture:** Mirror `config/model_profiles/*.toml` by placing 18 human-readable `SKILL.md` + `kestrel-skill.yaml` (plus L2 `references/checklist.md` where needed) folders under `config/skills/` and embedding them in `crates/core/src/builtin_skills.rs` via `include_str!`. Reuse `SkillMetadataManifest`, `select_and_resolve_skills`, `ProgressiveSkillLoader`, and `compose_skills` without creating a second registry or loader. Enforce `Option 2b` structural checks via an optional `column_types: Vec<TableColumnType>` field on `ContentBlock::Table` and `validate_strict_work_guardrails` inside `crates/tools-work`.

**Tech Stack:** Rust 2024 edition (`rust-version = "1.98"`, `unsafe_code = "forbid"`), `serde`/`serde_json`, `egui`/`eframe 0.38.0`, `fastframe-ui`.

**Spec:** [`docs/superpowers/specs/2026-12-20-default-harness-skills-design.md`](../specs/2026-12-20-default-harness-skills-design.md)

## Global Constraints
- Zero new Cargo dependencies; reuse `parse_skill_manifest_yaml`, `SkillMetadataManifest`, `select_and_resolve_skills`, `ProgressiveSkillLoader`, and `compose_skills`.
- Zero VRAM overhead and zero runtime filesystem I/O for built-in skills (`include_str!`).
- Every built-in `SKILL.md` L1 body stays concise (`estimated_tokens <= 260`); `skill_token_budget` capped at `2_500` in `runtime.rs`.
- Skills never bypass `Unified Permission Manager` or `Tool Execution Gate`.
- `Simple Mode` hides built-in skill IDs/badges completely; `Advanced Mode` shows built-ins read-only (`Edit`/`Delete` disabled), preserving **0 idle repaints** and AccessKit semantics.

## Review Focus
1. **User/project override precedence:** a disk skill with the same `slug` as a built-in (e.g. `xlsx-csv-sqlite`) must replace the built-in copy cleanly without duplicate entries.
2. **Numeric cell edge cases:** `"R$ 1.250,00"`, `"15%"`, `"$42"`, `"€9"` must fail `Currency`/`Percent`/`Number` validation, while `""` (empty/pending), `"-123.45"`, `"123.45"`, and `"=SUM(B2:B10)"` must pass.
3. **Total row detection:** Portuguese and English total rows (`Total`, `Soma`, `Subtotal`, `Média`, `Average`) in `Xlsx` must pass when backed by a formula in `rows` or `formulas` and fail when hardcoded statically.
4. **Backward compatibility:** existing `crates/tools-work/tests/roundtrip_formats.rs` and `artifacts_viz_diagrams_web.rs` fixtures without `column_types` must keep passing.
5. **Cross-harness isolation & budget:** `Code` harness never activates `Work`/`Learn` skills; `Research` never activates `Code` skills; total `HarnessProfile` + selected L0–L1 skills overhead stays `<= 2,500` tokens across all 5 harnesses.

---

### Task 1: Author 18 Built-in Skill Folders in `config/skills/`

**Files:**
- Create: `config/skills/<slug>/kestrel-skill.yaml` and `config/skills/<slug>/SKILL.md` for all 18 slugs:
  - `work`: `xlsx-csv-sqlite`, `pdf-summary-first`, `docx-structured-gen`, `pptx-outline-gen`, `mermaid-svg-diagrams`
  - `code`: `rust-cargo-workflow`, `git-safe-ops`, `minimal-diff-patch`, `test-driven-fix`
  - `research`: `grounded-citations`, `multi-source-synthesis`, `web-extract-clean`
  - `learn`: `socratic-hints`, `study-pack-generator`, `active-recall-quiz`, `code-kata-guide`
  - transversal: `atomic-dag-planning`, `tool-recovery-compact`
- Create (L2 on demand): `config/skills/xlsx-csv-sqlite/references/checklist.md`, `config/skills/docx-structured-gen/references/checklist.md`, `config/skills/pptx-outline-gen/references/checklist.md`

- [ ] **Step 1: Author manifests (`schema_version: 1`, `loading: progressive`, `provenance: builtin`, `estimated_tokens <= 260`) and tight L1 `SKILL.md` bodies enforcing every guardrail from Spec §4.1**
- [ ] **Step 2: Author concise L2 `references/checklist.md` files for spreadsheet typing/formulas and DOCX/PPTX layout limits**

---

### Task 2: Embed Built-in Skills & Wire `runtime.rs` (`crates/core`)

**Files:**
- Create: `crates/core/src/builtin_skills.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/src/small_model/skill_registry.rs`, `crates/core/src/runtime.rs`
- Test: `crates/core/tests/builtin_harness_skills_97415.rs`

**Interfaces:**
- Produces:
  - `pub fn load_builtin_harness_skills() -> (Vec<SkillRecord>, Vec<SkillMetadataManifest>)`
  - `pub fn builtin_skill_reference(slug: &str, rel_path: &str) -> Option<&'static str>`
  - `pub fn merge_skills_with_builtins(disk_skills: Vec<SkillRecord>, disk_manifests: Vec<SkillMetadataManifest>) -> (Vec<SkillRecord>, Vec<SkillMetadataManifest>)`

- [ ] **Step 1: Write `crates/core/tests/builtin_harness_skills_97415.rs`** verifying: all 18 parse cleanly with `SkillProvenance::Builtin` and `estimated_tokens <= 260`; `xlsx`/`csv` + `Work` activates `xlsx-csv-sqlite`; cross-harness isolation holds; combined overhead `<= 2,500` tokens for every harness; disk override wins on matching slug; `builtin_skill_reference` resolves L2 references in memory.
- [ ] **Step 2: Run test to confirm compile failure (missing `builtin_skills` module)**
- [ ] **Step 3: Implement `crates/core/src/builtin_skills.rs`, add pure in-memory L2 fallback in `ProgressiveSkillLoader::load_references_within_budget`, merge built-ins into `runtime.rs`, and tighten `skill_token_budget` `.clamp(400, 2_500)`**
- [ ] **Step 4: Run `cargo test -p kestrel-core --test builtin_harness_skills_97415 --test m9_small_model_optimization --test consolidation_96410 --offline --locked`** (Expected: PASS)

---

### Task 3: Strict Deterministic Work Guardrails (`crates/tools-work`)

**Files:**
- Modify: `crates/tools-work/src/artifacts.rs`, `crates/tools-work/src/lib.rs`
- Test: `crates/tools-work/tests/strict_guardrails.rs`

**Interfaces:**
- Produces:
  - `pub enum TableColumnType { Number, Currency, Percent, Date, Text }`
  - Optional `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub column_types: Vec<TableColumnType>` on `ContentBlock::Table`
  - `pub fn validate_strict_work_guardrails(spec: &StructuredArtifactSpec) -> Vec<String>`
  - `strict_guardrails: bool` argument on `work__create_artifact` defaulting to `true`

- [ ] **Step 1: Write `crates/tools-work/tests/strict_guardrails.rs`** covering Review Focus #2, #3, #4 (typed currency/percent/number rejection vs formulas/empty/signed decimals, XLSX total-row formula enforcement, DOCX `<= 6` / PPTX `<= 5` column ceiling, paragraph length caps, provenance check with `>= 2` data rows and empty `sources`, valid spreadsheet passing cleanly).
- [ ] **Step 2: Run test to confirm failure before implementation**
- [ ] **Step 3: Implement `TableColumnType`, `column_types`, `validate_strict_work_guardrails`, and wire `strict_guardrails` (default `true`) inside `work__create_artifact` and `work__validate_artifact` in `crates/tools-work/src/lib.rs`**
- [ ] **Step 4: Run `cargo test -p kestrel-tools-work --offline --locked`** (Expected: ALL PASS including legacy `roundtrip_formats` & `artifacts_viz_diagrams_web`)

---

### Task 4: UI Visibility (`Simple` vs. `Advanced`) & Full Workspace Verification

**Files:**
- Modify: `crates/ui-egui/src/skills_view.rs`, `crates/core/src/runtime.rs` (only if `skills_cache` needs built-in metadata visibility in `Advanced Mode`)
- Test: `crates/ui-egui/tests/m9_skills_templates_ui.rs` (extend with built-in visibility check)

- [ ] **Step 1: Update `skills_view.rs` so `SkillProvenance::Builtin` skills are hidden when `!state.settings.advanced_mode` and shown read-only with a `"Built-in"` badge (`Edit`/`Delete` disabled) when `state.settings.advanced_mode == true`, keeping composer untouched**
- [ ] **Step 2: Add UI test asserting built-in skills hidden in `Simple Mode`, read-only in `Advanced Mode`, and **0 idle repaints****
- [ ] **Step 3: Run full verification gate:**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --offline --locked -- -D warnings`
  - `cargo test --workspace --offline --locked`
  - `cargo build --release -p kestrel-desktop --offline --locked`
