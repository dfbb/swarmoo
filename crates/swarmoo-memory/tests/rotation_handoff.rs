use std::fs;

use swarmoo_core::{PowCommandResult, PowEvidence};
use swarmoo_memory::{
    DEFAULT_ROTATION_THRESHOLD, HandoffInput, RotationReason, SubSessionSummary, build_handoff_md,
    estimate_tokens, evaluate_rotation, format_sub_session_summary,
};
use tempfile::tempdir;

#[test]
fn rotation_evaluator_triggers_at_60_percent_or_milestone_only() {
    let below = evaluate_rotation(599, 1000, DEFAULT_ROTATION_THRESHOLD, false);
    assert!(!below.should_rotate);
    assert_eq!(below.reason, None);
    assert!((below.usage_ratio - 0.599).abs() < 1e-4);

    let at_threshold = evaluate_rotation(600, 1000, DEFAULT_ROTATION_THRESHOLD, false);
    assert!(at_threshold.should_rotate);
    assert_eq!(at_threshold.reason, Some(RotationReason::BudgetThreshold));

    let milestone = evaluate_rotation(200, 1000, DEFAULT_ROTATION_THRESHOLD, true);
    assert!(milestone.should_rotate);
    assert_eq!(milestone.reason, Some(RotationReason::MilestoneComplete));

    let zero_budget = evaluate_rotation(100, 0, DEFAULT_ROTATION_THRESHOLD, false);
    assert!(!zero_budget.should_rotate);
    assert_eq!(zero_budget.reason, None);
}

#[test]
fn sub_session_summary_is_concise_and_bounded() {
    let summary = SubSessionSummary {
        job_name: "nightly-audit".into(),
        outcome: "passed".into(),
        verified_facts: (0..40)
            .map(|i| format!("fact-{i}: verified invariant with clean exit status"))
            .collect(),
        next_action: Some("review PR #12".into()),
    };
    let text = format_sub_session_summary(&summary, 120);
    assert!(text.contains("nightly-audit"));
    assert!(text.contains("passed"));
    assert!(estimate_tokens(&text) <= 120);
}

#[test]
fn handoff_md_contains_required_sections_without_mutating_repo() {
    let dir = tempdir().unwrap();
    let sentinel = dir.path().join("README.md");
    fs::write(&sentinel, "untouched\n").unwrap();

    let handoff = build_handoff_md(&HandoffInput {
        task_id: Some("task-42".into()),
        goals: vec!["Finish SQLite WAL store".into()],
        verified_progress: vec!["CAS tests green".into()],
        pow_evidence: Some(PowEvidence {
            commands: vec![PowCommandResult {
                command: "cargo test -p swarmoo-store".into(),
                exit_code: 0,
                summary: "12 passed".into(),
            }],
            diff_stat: "4 files changed".into(),
            notes: Some("0 warnings".into()),
            ratchets: vec![],
        }),
        remaining_work: vec!["Wire DaemonHarness in Ticket 11".into()],
        key_paths: vec!["crates/swarmoo-store/src/lib.rs".into()],
    });

    assert!(handoff.contains("# Handoff (task-42)"));
    assert!(handoff.contains("## Goals"));
    assert!(handoff.contains("Finish SQLite WAL store"));
    assert!(handoff.contains("## Verified Progress"));
    assert!(handoff.contains("CAS tests green"));
    assert!(handoff.contains("## Proof of Work"));
    assert!(handoff.contains("cargo test -p swarmoo-store (exit 0): 12 passed"));
    assert!(handoff.contains("4 files changed"));
    assert!(handoff.contains("## Remaining Work"));
    assert!(handoff.contains("Wire DaemonHarness in Ticket 11"));
    assert!(handoff.contains("## Key Paths"));
    assert!(handoff.contains("crates/swarmoo-store/src/lib.rs"));

    // Repo must remain untouched (no handoff.md created on disk).
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched\n");
    assert!(!dir.path().join("handoff.md").exists());
}
