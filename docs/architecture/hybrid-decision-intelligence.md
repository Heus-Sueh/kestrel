# Hybrid Decision Intelligence & Adaptive Agent Control Architecture

**Guiding Principle:** *Use probabilistic intelligence to choose among possibilities, deterministic software to enforce correctness, and independent evidence to establish success.*

---

## 1. Position in Kestrel's Architecture

The Hybrid Decision Layer sits strictly between the **Primary LLM** and the **Deterministic Agent Runtime** inside `crates/core/src/decision/`. It coordinates existing Kestrel subsystems without duplicating or replacing `Planner`, `ToolRegistry`, `GoalContract`/`PolicyGate` (`M10.6a`), `ContextEngine` (`M8`/`M10.6b`), `Small-Model Optimization` (`M9`), `Tool Call Reliability` (`M10`), `Subagents` (`M10.6c`), or `Model Routing` (`M12`).

| Module | Responsibility |
|---|---|
| `crates/core/src/decision/contracts.rs` | 11 primary `Decision` variants, 6 `DecisionCategory` groups, strict 7-tier `DecisionPriorityTier`, `DecisionCandidate`, `DecisionRecommendation`, `DecisionModelCapabilities`, and dyn-compatible `DecisionModel` trait. |
| `crates/core/src/decision/context.rs` | `DecisionContext` + `DecisionContextBuilder` assembling bounded structured state (`Compact` 384-token and `Extended` 768-token profiles) from `GoalContract`, `ExecutionPlan`, `ToolRegistry`, `ContextAssemblyReport`, `SystemStats`, `ToolCallValidationReport`, `ToolIntentDetection`, and `CompletionVerificationReport`. |
| `crates/core/src/decision/candidates_and_validation.rs` | Finite, policy-filtered `generate_decision_candidates` (enforcing `ToolRegistry` availability, `PolicyGate`, and subagent scope), architecture-specific `ConfidenceThresholdPolicy` (score/margin abstention + held-out calibration), and mandatory `DecisionValidator`. |
| `crates/core/src/decision/deterministic_and_hybrid.rs` | `DeterministicDecisionEngine` (Tiers 1–5 invariants + safe fallback), `RerankerDecisionModel` (wrapping `RerankProvider`), `SupervisedClassifierDecisionModel` (wrapping `SupervisedClassifierBackend`), `GenerativeDecisionModel` (wrapping `AiProvider` + M9 structured output), `AdaptiveDecisionPolicies`, and `HybridDecisionCoordinator`. |
| `crates/core/src/decision/scheduling_learning_eval.rs` | `DecisionResourceScheduler` (`LowMemory`, `Balanced`, `LowLatency`, `MaximumThroughput`, sequential-by-default on `<= 16 GiB` VRAM, CPU fallback, pressure unloading, pure-state caching), `DecisionTrace`, leakage-free `build_validated_decision_dataset`, 5-candidate catalog (`Qwen3-Reranker-0.6B`, `BGE-reranker-v2-m3`, `mDeBERTa-v3-base`, `SetFit`, `SmolLM2-360M-Instruct`), and 7-baseline `compute_decision_evaluation_report` + end-to-end `evaluate_candidate_promotion` gate. |

---

## 2. Priority Hierarchy & Security Invariants

1. **System & security policies** (`UserCancelled`, `PermissionDenied`)
2. **User approval requirements** (`PendingUserApproval`)
3. **Goal Contract invariants** (`GoalContractViolated`)
4. **Execution integrity & resource safety** (`ContextBudgetExceeded`, `ToolUnavailable`, `LoopDetected`, `RecoveryBudgetExhausted`)
5. **Required workflow dependencies** (`BlockedPlanDependency`, `RequiredVerificationPending`, structural tool errors)
6. **Lightweight Decision Model recommendations** (strictly constrained to Kestrel-generated candidate IDs, subject to `DecisionValidator` + confidence abstention)
7. **Optional optimization preferences** (adaptive historical tool preference, selective retrieval, model escalation)

- Model recommendations **never** grant permissions, **never** execute raw model-generated instructions, and **never** override `PolicyGate`, `GoalContract`, or user approval.
- Subagents receive only their attenuated tool list and child `GoalContract` and are blocked from triggering parent `ChangeModel` decisions.
- Decision Models are **optional** and **never** promoted solely on classification accuracy: `evaluate_candidate_promotion` requires measurable end-to-end `task_completion_rate` improvement over the deterministic baseline within hardware memory and latency ceilings.
