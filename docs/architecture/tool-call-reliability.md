# Tool Call Reliability & Structural Recovery Architecture

**Milestone Extension:** `M10 — Unified Tool Runtime & Coding Agent` + `M9 Small-Model Optimization Layer`  
**Core Principle:** *The model proposes actions; Kestrel validates, authorizes, recovers, and executes them.*

---

## 1. Module Responsibilities

| Module | Responsibility |
|---|---|
| `crates/core/src/tool_reliability/contracts.rs` | Typed `ToolIntentCategory` (11 capability categories), `ToolResponseClassification` (10 states), `ToolChoiceMode`, `BackendToolCapabilities`, model-identity/revision `ToolCallingReliabilityProfile`, and privacy-safe `ToolReliabilityEvent` (never embedding raw sensitive tool arguments or secrets). |
| `crates/core/src/tool_reliability/intent_detector.rs` | Deterministic multi-signal **Tool Intent Detection Engine** with extensible `IntentPatternRegistry` (English + Portuguese built-in packs + `register_language_pack`), target cues, plan/GoalContract/history signals, and **False Positive Prevention** (suppressing hypothetical, explanatory, quoted/code-only, question/permission-offer, negated/declined, and past/already-completed utterances). |
| `crates/core/src/tool_reliability/validator.rs` | **Structural Tool Call Validator** (reusing `kestrel_core::structured::validate_json_against_schema` against `ToolRegistry` schemas), **Streaming Tool Call Tracker** (partial stream tracking, interruption preservation, duplicate execution guard by call ID and canonical JSON signature), and **Compact Tool Schema Optimizer**. |
| `crates/core/src/tool_reliability/recovery.rs` | **Tool Intent & Execution Mismatch Detector**, bounded **Tool Call Recovery Controller** (default max 2 attempts per step, per-category budgets, duplicate-prompt fingerprint guard, loop detection, cancellation), **Trusted Recovery Prompt Builder** (schemas strictly sourced from `ToolRegistry`), backend-aware `select_backend_tool_choice`, and constrained argument schema helper. |
| `crates/core/src/tool_reliability/metrics_eval.rs` | `ToolReliabilityMetrics` separating `initial_structural_successes` from `recovery_assisted_successes` alongside `false_positive_rate` and `duplicate_tool_execution_rate`, plus deterministic multi-strategy comparison (`Baseline`, `ToolFirstPrompting`, `IntentDetectionOnly`, `TargetedRecovery`, `ForcedToolChoice`, `Combined`). |
| `crates/providers/src/tool_capabilities.rs` & `openai_chat.rs` | Backend capability resolution (`LemonadeProvider` vs conservative `OpenAiCompatibleProvider`) and safe `tool_choice` wire mapping (`"auto"`, `"none"`, `"required"`, or `{"type":"function","function":{"name":"..."}}` strictly validated against registered tools). |
| `crates/core/src/small_model/prompt_and_memory.rs` | Concise, KV-cache-stable **Tool-First Prompting** placed in `persistent_prefix` only when tools are active (omitted on ordinary chat turns). |
| `crates/core/src/runtime.rs` | Runtime loop integration wiring validation, intent detection, mismatch recovery, duplicate-call prevention, `PolicyGate` + user approval enforcement, and privacy-safe `ContextTraceEntry` observability for Advanced Mode. |

---

## 2. Security & Integrity Invariants

1. **No Permission Bypass:** Intent detection never grants permission or executes a tool. Every recovered tool call flows through `StructuralToolCallValidator`, `StreamingToolCallTracker`, `PolicyGate::evaluate`, and the existing user approval pipeline.
2. **Trusted Schemas Only:** Recovery prompts pull tool names and JSON schemas exclusively from `ToolRegistry` (`ToolDefinition`); untrusted model prose can never redefine schemas or authorization rules.
3. **Bounded Deterministic Termination:** Default max 2 recovery attempts per step, per-category caps, prompt fingerprinting (rejecting identical retries), recovery loop detection, and immediate cancellation support.
4. **No Blind Unavailable-Tool Retries:** `ToolNotAvailable` is classified as `RecoveryStrategyKind::UnavailableTool` (`recovery_eligible = false`).
5. **Simplicity-First UX & Privacy:** Operates automatically and unobtrusively in Simple Mode via Agent Activity; inspectable in Advanced Mode via Context Inspector without persisting sensitive tool arguments in telemetry.
