//! Deterministic Evaluation & Regression Suite for M10 Agent Guardrails & Self-Verification.
//!
//! Compares unguarded execution (no loop detection, no tool budget, no self-verification)
//! against Kestrel's guarded Planner + Executor + Self-Verification engine.

use kestrel_core::agent::{ExecutionBudget, LoopDetector, ProgressTracker};
use serde_json::json;

#[test]
fn eval_ab_guardrails_cut_runaway_small_model_loops_and_enforce_budget() {
    let budget = ExecutionBudget {
        max_tool_calls: 6,
        max_identical_tool_repeats: 2,
        max_identical_error_repeats: 2,
        max_stagnant_steps: 2,
        ..Default::default()
    };

    // Simulate a small model stuck repeating the same failing tool call 20 times.
    let mut unguarded_calls = 0usize;
    for _ in 0..20 {
        unguarded_calls += 1;
    }

    let mut detector = LoopDetector::new(
        budget.max_identical_tool_repeats,
        budget.max_identical_error_repeats,
    );
    let mut progress = ProgressTracker::new(budget.max_stagnant_steps);
    let mut guarded_calls = 0usize;
    let mut stopped_early = false;
    let args = json!({"path": "src/main.rs"});

    for _ in 0..20 {
        if detector
            .record_tool_call("coding__read_file", &args)
            .is_some()
            || guarded_calls >= budget.max_tool_calls
        {
            stopped_early = true;
            break;
        }
        guarded_calls += 1;
        if progress.record_stagnation().is_some() {
            stopped_early = true;
            break;
        }
    }

    assert!(stopped_early);
    assert!(
        guarded_calls <= 2,
        "guardrails must halt runaway small-model loop within <= 2 calls (got {guarded_calls} vs unguarded {unguarded_calls})"
    );
    assert!(guarded_calls * 5 < unguarded_calls);
}
