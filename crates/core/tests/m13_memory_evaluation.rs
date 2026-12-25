//! Task 59317 Phase 6 (§12) — Comparative 15-scenario evaluation across all 4 memory modes.

use kestrel_core::evaluation::{
    MemoryEvalMode, format_memory_eval_markdown, run_memory_evaluation_suite,
};

#[test]
fn comparative_memory_evaluation_suite_all_15_scenarios_and_4_modes() {
    let summaries = run_memory_evaluation_suite();
    assert_eq!(summaries.len(), 4);

    let table = format_memory_eval_markdown(&summaries);
    println!("\n{table}");

    let det = summaries
        .iter()
        .find(|s| s.mode == MemoryEvalMode::DeterministicOnly)
        .unwrap();
    let sem = summaries
        .iter()
        .find(|s| s.mode == MemoryEvalMode::SemanticOnly)
        .unwrap();
    let async_obs = summaries
        .iter()
        .find(|s| s.mode == MemoryEvalMode::AsyncObservationConsolidation)
        .unwrap();
    let hybrid = summaries
        .iter()
        .find(|s| s.mode == MemoryEvalMode::FullHybrid)
        .unwrap();

    // Every mode evaluates all 15 mandatory scenarios.
    for s in &summaries {
        assert_eq!(s.total_scenarios, 15);
        assert_eq!(s.outcomes.len(), 15);
    }

    // Full Hybrid must pass all 15/15 scenarios with zero persistence false positives,
    // zero explicit-preference false negatives, zero chat-path latency overhead, and 100%
    // consolidation failure recovery.
    assert_eq!(
        hybrid.scenarios_passed,
        15,
        "FullHybrid failed scenarios: {:?}",
        hybrid
            .outcomes
            .iter()
            .filter(|o| !o.passed)
            .collect::<Vec<_>>()
    );
    assert_eq!(hybrid.false_positives, 0);
    assert_eq!(hybrid.false_negatives_explicit, 0);
    assert!((hybrid.added_chat_latency_ms - 0.0).abs() < f64::EPSILON);
    assert!((hybrid.dedup_quality - 1.0).abs() < f64::EPSILON);
    assert!((hybrid.scope_accuracy - 1.0).abs() < f64::EPSILON);
    assert!((hybrid.consolidation_recovery_rate - 1.0).abs() < f64::EPSILON);

    // Full Hybrid strictly outperforms DeterministicOnly and SemanticOnly.
    assert!(hybrid.scenarios_passed > det.scenarios_passed);
    assert!(hybrid.scenarios_passed > sem.scenarios_passed);
    assert!(hybrid.added_chat_latency_ms < sem.added_chat_latency_ms);
    assert!(hybrid.estimated_tokens < sem.estimated_tokens);
    assert!(async_obs.scenarios_passed > det.scenarios_passed);
    assert!((async_obs.added_chat_latency_ms - 0.0).abs() < f64::EPSILON);
}
