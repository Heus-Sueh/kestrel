# M9 Extension — Small-Model Optimization & Adaptive Skill Orchestration Engine

## 1. Overview

Kestrel's Small-Model Optimization Layer extends `M9 — Skills, Prompt Templates & Structured Output Reliability` so small local language models (e.g., 4B–14B models on 8–16 GiB VRAM) execute reliably without requiring a second LLM for Skill selection, orchestration, or routine verification.

All domain contracts live in `crates/core/src/small_model/`, persistence lives in `crates/storage` (`SQLite v9` + optional `kestrel-skill.yaml` discovery), and UI controls preserve Simple Mode zero-config defaults while exposing pinning and Context Observability diagnostics in Advanced Mode.

## 2. Module Breakdown

| Module | Parts Covered | Key Contracts |
|---|---|---|
| `crates/core/src/small_model/skill_registry.rs` | Parts A, B, C, D | `SkillMetadataManifest`, `parse_skill_manifest_yaml`, `validate_skill_manifest`, `classify_task`, `SkillSelectionPolicy`, `select_and_resolve_skills`, `ProgressiveSkillLoader`, `compose_skills` |
| `crates/core/src/small_model/prompt_and_memory.rs` | Parts E, F | `ExecutionPhase`, `TaskExecutionTemplate`, `builtin_template_for_task`, `compose_adaptive_prompt`, `StructuredWorkingMemory` |
| `crates/core/src/small_model/tools_workflow_recovery.rs` | Parts G, H, I, J | `optimize_tools_for_task`, `filter_tool_output`, `normalize_tool_error`, `DeterministicWorkflow`, `run_deterministic_workflow`, `FailureCategory` (13 variants), `RetryBudgetTracker`, `build_targeted_repair_packet`, `verify_completion_evidence` |
| `crates/core/src/small_model/profiles_cache_eval.rs` | Parts K, L, M, N, O | `ModelProfileRegistry`, `ExecutionResultCache`, `ExecutionPatternRecord`, `FailurePatternRecord`, `RuntimePerformanceProfile`, `assess_memory_pressure`, `recommend_inference_plan`, `EvalMode` (8 modes), `compare_eval_runs`, `calibrate_model_from_runs`, `validate_distillation_dataset`, `LoraAdapterMetadata` |

## 3. Persistence & Backward Compatibility

- **Plain `SKILL.md` compatibility:** Skills without `kestrel-skill.yaml` continue working identically; `LocalSkillStore::discover_skill_manifests` optionally parses and validates `kestrel-skill.yaml` alongside `SKILL.md`.
- **SQLite `v9` (`crates/storage/src/migrations.rs`, `sqlite.rs`):**
  - `working_memory_states` (cascades on conversation delete)
  - `skill_execution_stats` (powers historical ranking only once `samples >= 5`)
  - `execution_patterns` & `failure_patterns` (project-isolated, TTL-bounded, verified provenance)
- **Settings (`AppSettings::pinned_skills`):** Persists user-pinned skill slugs in `settings.toml` while never silently reactivating disabled skills.

## 4. Security & Authority Guarantees

- **Instruction Hierarchy:** `SystemPolicy > GoalContract > ExplicitUser > RuntimePermissions > SelectedSkills > OptionalGuidance`.
- **Policy Isolation:** Manifests cannot declare privilege-escalation capabilities (`bypass_policy`, `disable_approval`, etc.) or traversal paths (`..`); references are wrapped under `TrustSource::ProjectDocument`; deterministic workflows always invoke `PolicyGate` and mandatory approval gates for protected steps; `ExecutionResultCache` isolates projects and refuses caching permission decisions.
- **No Second LLM Required:** Task classification, weighted ranking, dependency/cycle/conflict resolution, error classification, and objective verification are 100% deterministic Rust.
