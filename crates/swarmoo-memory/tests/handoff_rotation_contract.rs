use std::collections::BTreeSet;
use std::fs;

use swarmoo_core::{
    AssetLayer, AuditLayer, AuditSnapshotRef, AuditSummaryRef, AuditVerdict, CheckpointCommit,
    DistilledContextLayer, DistillerStatus, EnforcedRunPolicy, HandoffKind,
    MilestoneExecutionMode, MilestoneRecord, MilestoneStatus, ModelSlot, OrchestrationConfig,
    RatchetLedgerEntry, ResolvedCapabilityBundle, ResolvedSkillEntry, RiskLane,
    SkillActivationMode, SwarmooPaths,
};
use swarmoo_memory::{
    BundleHotMemoryInput, DEFAULT_HARD_CONSTRAINT, DEFAULT_ROTATION_THRESHOLD,
    GenerationRotationInput, GenerationRotationPolicy, GenerationRotationTrigger,
    HOT_TOKEN_BUDGET, HandoffBuildInput, HandoffBuilder, HandoffHotMemoryInput,
    HandoffValidationError, LiveDbHandoffState, MemoryError, ORCHESTRATION_HOT_TOKEN_BUDGET,
    RotationEvaluator, compile_hot_memory, compile_hot_memory_with_handoff, compute_truth_sha256,
    estimate_tokens, render_handoff_md, sha256_hex, validate_handoff_for_resume,
    write_audit_mirror, write_failover_handoff_mirror, write_generation_handoff_mirror,
    write_plan_mirror,
};
use tempfile::tempdir;

fn base_input() -> GenerationRotationInput {
    GenerationRotationInput {
        input_tokens: 0,
        output_tokens: 0,
        context_budget_tokens: 100_000,
        turns_executed: 0,
        started_at_secs: 1_000,
        now_secs: 1_000,
        milestone_complete: false,
        has_remaining_milestones: true,
        manual_rotate: false,
        no_progress_streak: 0,
    }
}

#[test]
fn rotation_evaluator_preserves_bot_60_percent_and_triggers_all_6_orchestration_reasons() {
    // Resident Bot PTY default stays 0.60 unchanged.
    assert!((DEFAULT_ROTATION_THRESHOLD - 0.60).abs() < 1e-6);

    let policy = GenerationRotationPolicy::from(&OrchestrationConfig::default());
    assert!((policy.token_ratio_threshold - 0.70).abs() < 1e-6);
    assert_eq!(policy.max_turns_per_generation, 20);
    assert_eq!(policy.max_generation_wall_clock_secs, 3_600);
    assert_eq!(policy.no_progress_streak_limit, 3);

    let evaluator = RotationEvaluator::new(policy);

    // Below all thresholds: no rotation.
    let quiet = evaluator.evaluate(&GenerationRotationInput {
        input_tokens: 40_000,
        output_tokens: 29_999,
        turns_executed: 19,
        now_secs: 4_599,
        no_progress_streak: 2,
        ..base_input()
    });
    assert!(!quiet.should_rotate);
    assert_eq!(quiet.trigger, None);

    // 1. TokenRatioThreshold at exact 0.70 (input + output).
    let token_hit = evaluator.evaluate(&GenerationRotationInput {
        input_tokens: 45_000,
        output_tokens: 25_000,
        ..base_input()
    });
    assert!(token_hit.should_rotate);
    assert_eq!(
        token_hit.trigger,
        Some(GenerationRotationTrigger::TokenRatioThreshold)
    );
    assert!((token_hit.usage_ratio - 0.70).abs() < 1e-5);

    // Zero context budget never divides by zero or fires TokenRatioThreshold.
    let zero_budget = evaluator.evaluate(&GenerationRotationInput {
        input_tokens: 50_000,
        context_budget_tokens: 0,
        ..base_input()
    });
    assert!(!zero_budget.should_rotate);
    assert_eq!(zero_budget.usage_ratio, 0.0);

    // 2. TurnLimit at 20 turns.
    let turn_hit = evaluator.evaluate(&GenerationRotationInput {
        turns_executed: 20,
        ..base_input()
    });
    assert!(turn_hit.should_rotate);
    assert_eq!(turn_hit.trigger, Some(GenerationRotationTrigger::TurnLimit));

    // 3. WallClockWindow at 3600s elapsed.
    let clock_hit = evaluator.evaluate(&GenerationRotationInput {
        started_at_secs: 1_000,
        now_secs: 4_600,
        ..base_input()
    });
    assert!(clock_hit.should_rotate);
    assert_eq!(
        clock_hit.trigger,
        Some(GenerationRotationTrigger::WallClockWindow)
    );

    // 4. MilestoneComplete triggers when remaining milestones > 0, not on final milestone.
    let ms_mid = evaluator.evaluate(&GenerationRotationInput {
        milestone_complete: true,
        has_remaining_milestones: true,
        ..base_input()
    });
    assert!(ms_mid.should_rotate);
    assert_eq!(
        ms_mid.trigger,
        Some(GenerationRotationTrigger::MilestoneComplete)
    );

    let ms_final = evaluator.evaluate(&GenerationRotationInput {
        milestone_complete: true,
        has_remaining_milestones: false,
        ..base_input()
    });
    assert!(!ms_final.should_rotate);
    assert_eq!(ms_final.trigger, None);

    // 5. ManualRotate always triggers.
    let manual = evaluator.evaluate(&GenerationRotationInput {
        manual_rotate: true,
        ..base_input()
    });
    assert!(manual.should_rotate);
    assert_eq!(manual.trigger, Some(GenerationRotationTrigger::ManualRotate));

    // 6. NoProgressStall triggers at 3 consecutive unchanged same-gen turns.
    let stall = evaluator.evaluate(&GenerationRotationInput {
        no_progress_streak: 3,
        ..base_input()
    });
    assert!(stall.should_rotate);
    assert_eq!(
        stall.trigger,
        Some(GenerationRotationTrigger::NoProgressStall)
    );
}

fn sample_build_input() -> HandoffBuildInput {
    HandoffBuildInput {
        id: "ho-0001".into(),
        run_id: "run-1".into(),
        generation_from: 1,
        generation_to: 2,
        handoff_kind: HandoffKind::GenerationRotation,
        created_at: 1_700_000_000,
        immutable_goal: "Ship dual-layer handoff safely".into(),
        hard_constraints: vec!["Preserve write_allowlist".into()],
        completed_milestone_ids: BTreeSet::from(["ms-1".into()]),
        completed_task_ids: BTreeSet::from(["t-1".into()]),
        remaining_milestone_ids: BTreeSet::from(["ms-2".into()]),
        remaining_task_ids: BTreeSet::from(["t-2".into()]),
        branch: Some("swarmoo/orch/run-1".into()),
        base_commit_sha: Some("0123456789abcdef0123456789abcdef01234567".into()),
        head_commit_sha: Some("fedcba9876543210fedcba9876543210fedcba98".into()),
        checkpoint_commits: vec![CheckpointCommit {
            milestone_id: "ms-1".into(),
            commit_sha: "abcdef0123456789abcdef0123456789abcdef01".into(),
        }],
        git_diff_stat: "2 files changed, 40 insertions(+)".into(),
        diff_digest: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        ratchet_ledger: vec![RatchetLedgerEntry {
            id: "r-unit".into(),
            kind: "cargo_test".into(),
            passed: true,
            summary: "ok base=0123456789abcdef0123456789abcdef01234567".into(),
            verified_by_daemon: true,
        }],
        audit_ledger: vec![AuditSummaryRef {
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::DeterministicRatchet,
            approved: true,
            open_blockers: 0,
            diff_digest: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        }],
        raw_distilled: None,
        distiller_status: DistillerStatus::Skipped,
        distiller_max_tokens: 600,
    }
}

#[test]
fn sha256_matches_nist_vectors_and_handoff_builder_separates_layers_with_redaction() {
    // Known-good NIST FIPS 180-4 test vectors.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );

    // Entry secret in immutable_goal or hard_constraints is rejected.
    let mut bad_goal = sample_build_input();
    bad_goal.immutable_goal = "Use Bearer supersecrettoken1234567890".into();
    assert_eq!(
        HandoffBuilder::build(bad_goal).unwrap_err().code(),
        "secret_detected_in_input"
    );

    let mut bad_constraint = sample_build_input();
    bad_constraint.hard_constraints = vec!["api_key=sk-1234567890abcdefghij".into()];
    assert!(matches!(
        HandoffBuilder::build(bad_constraint),
        Err(HandoffValidationError::SecretDetected { .. })
    ));

    // Empty constraints get default invariant; non-Git optional fields allowed.
    let mut non_git = sample_build_input();
    non_git.hard_constraints.clear();
    non_git.branch = None;
    non_git.base_commit_sha = None;
    non_git.head_commit_sha = None;
    non_git.checkpoint_commits.clear();
    let non_git_handoff = HandoffBuilder::build(non_git).unwrap();
    assert_eq!(
        non_git_handoff.truth.hard_constraints,
        vec![DEFAULT_HARD_CONSTRAINT.to_owned()]
    );
    assert_eq!(non_git_handoff.truth.branch, None);
    assert_eq!(non_git_handoff.truth.base_commit_sha, None);
    assert_eq!(non_git_handoff.truth.head_commit_sha, None);
    assert_eq!(
        non_git_handoff.truth_sha256,
        compute_truth_sha256(&non_git_handoff.truth)
    );

    // Layer B scrubs secrets + host home paths, preserves lowercase 40/64-char hex SHAs,
    // and clamps total tokens to distiller_max_tokens.
    let commit_sha = "0123456789abcdef0123456789abcdef01234567";
    let mut with_distilled = sample_build_input();
    with_distilled.distiller_status = DistillerStatus::Succeeded;
    with_distilled.distiller_max_tokens = 80;
    with_distilled.raw_distilled = Some(DistilledContextLayer {
        key_decisions: vec![format!(
            "Pinned commit {commit_sha} from /Users/alice/repo with Bearer abcdefghijklmnopqrstuvwxyz1234"
        )],
        dead_ends: vec!["Avoid /home/bob/cache; ".repeat(25)],
        open_risks: vec!["token=sk-abcdefghijklmnopqrstuvwx".into()],
        recommended_next_action: Some("Continue ms-2 with commit 0123456789abcdef0123456789abcdef01234567".into()),
    });
    let built = HandoffBuilder::build(with_distilled).unwrap();
    let distilled = built.distilled.expect("succeeded distiller must populate Layer B");
    let combined = format!(
        "{} {} {} {}",
        distilled.recommended_next_action.clone().unwrap_or_default(),
        distilled.key_decisions.join(" "),
        distilled.dead_ends.join(" "),
        distilled.open_risks.join(" ")
    );
    assert!(combined.contains(commit_sha));
    assert!(!combined.contains("abcdefghijklmnopqrstuvwxyz1234"));
    assert!(!combined.contains("sk-abcdefghijklmnopqrstuvwx"));
    assert!(!combined.contains("/Users/alice"));
    assert!(!combined.contains("/home/bob"));
    assert!(estimate_tokens(&combined) <= 80);

    // Degraded distiller keeps Layer A intact and leaves Layer B empty with scrubbed reason.
    let mut degraded = sample_build_input();
    degraded.distiller_status = DistillerStatus::Degraded {
        reason: "timeout reading /Users/alice/tmp with Bearer secretvalue9876543210".into(),
    };
    degraded.raw_distilled = Some(DistilledContextLayer {
        key_decisions: vec!["should be dropped".into()],
        ..Default::default()
    });
    let deg_handoff = HandoffBuilder::build(degraded).unwrap();
    assert_eq!(deg_handoff.distilled, None);
    match &deg_handoff.distiller_status {
        DistillerStatus::Degraded { reason } => {
            assert!(reason.contains("timeout"));
            assert!(!reason.contains("/Users/alice"));
            assert!(!reason.contains("secretvalue9876543210"));
        }
        other => panic!("expected degraded status, got {other:?}"),
    }
    assert_eq!(deg_handoff.truth_sha256.len(), 64);
}

fn sample_live_db() -> LiveDbHandoffState {
    LiveDbHandoffState {
        run_id: "run-1".into(),
        expected_generation: 2,
        objective: "Ship dual-layer handoff safely".into(),
        persisted_constraints: vec!["Preserve write_allowlist".into()],
        completed_milestone_ids: BTreeSet::from(["ms-1".into()]),
        all_non_cancelled_milestone_ids: BTreeSet::from(["ms-1".into(), "ms-2".into()]),
        completed_task_ids: BTreeSet::from(["t-1".into()]),
        all_non_cancelled_task_ids: BTreeSet::from(["t-1".into(), "t-2".into()]),
    }
}

#[test]
fn validate_handoff_for_resume_enforces_hash_partition_constraints_and_secrets() {
    let mut input = sample_build_input();
    input.distiller_status = DistillerStatus::Succeeded;
    input.raw_distilled = Some(DistilledContextLayer {
        key_decisions: vec!["Retain sha=0123456789abcdef0123456789abcdef01234567".into()],
        ..Default::default()
    });
    let valid = HandoffBuilder::build(input).unwrap();
    let db = sample_live_db();
    validate_handoff_for_resume(&valid, &db).expect("valid handoff must pass fence");

    // 1. run_id / generation_to mismatch.
    let mut wrong_run = db.clone();
    wrong_run.run_id = "run-other".into();
    assert!(matches!(
        validate_handoff_for_resume(&valid, &wrong_run),
        Err(HandoffValidationError::RunIdMismatch { .. })
    ));
    let mut wrong_gen = db.clone();
    wrong_gen.expected_generation = 3;
    assert!(matches!(
        validate_handoff_for_resume(&valid, &wrong_gen),
        Err(HandoffValidationError::GenerationMismatch { .. })
    ));

    // 2. SHA-256 tamper rejected.
    let mut tampered = valid.clone();
    tampered.truth.git_diff_stat = "tampered".into();
    assert_eq!(
        validate_handoff_for_resume(&tampered, &db)
            .unwrap_err()
            .code(),
        "handoff_hash_mismatch"
    );

    // 3. Completed ID set mismatch rejected (milestone and task).
    let mut bad_completed_ms = valid.clone();
    bad_completed_ms.truth.completed_milestone_ids.insert("ms-2".into());
    bad_completed_ms.truth.remaining_milestone_ids.clear();
    bad_completed_ms.truth_sha256 = compute_truth_sha256(&bad_completed_ms.truth);
    assert_eq!(
        validate_handoff_for_resume(&bad_completed_ms, &db)
            .unwrap_err()
            .code(),
        "handoff_completed_set_mismatch"
    );

    let mut bad_completed_task = valid.clone();
    bad_completed_task.truth.completed_task_ids.clear();
    bad_completed_task.truth.remaining_task_ids.insert("t-1".into());
    bad_completed_task.truth_sha256 = compute_truth_sha256(&bad_completed_task.truth);
    assert_eq!(
        validate_handoff_for_resume(&bad_completed_task, &db)
            .unwrap_err()
            .code(),
        "handoff_completed_set_mismatch"
    );

    // 4. Overlap between completed and remaining rejected.
    let mut overlap = valid.clone();
    overlap.truth.remaining_milestone_ids.insert("ms-1".into());
    overlap.truth_sha256 = compute_truth_sha256(&overlap.truth);
    assert_eq!(
        validate_handoff_for_resume(&overlap, &db)
            .unwrap_err()
            .code(),
        "handoff_overlap_violation"
    );

    // 5. Incomplete partition (dropped remaining ID) and extra unknown ID rejected.
    let mut dropped = valid.clone();
    dropped.truth.remaining_task_ids.clear();
    dropped.truth_sha256 = compute_truth_sha256(&dropped.truth);
    assert_eq!(
        validate_handoff_for_resume(&dropped, &db)
            .unwrap_err()
            .code(),
        "handoff_partition_incomplete"
    );

    let mut unknown = valid.clone();
    unknown.truth.remaining_milestone_ids.insert("ms-99".into());
    unknown.truth_sha256 = compute_truth_sha256(&unknown.truth);
    assert_eq!(
        validate_handoff_for_resume(&unknown, &db)
            .unwrap_err()
            .code(),
        "handoff_partition_incomplete"
    );

    // 6. Missing/mismatched goal or dropped persisted constraint rejected.
    let mut missing_constraint = valid.clone();
    missing_constraint.truth.hard_constraints = vec!["other constraint".into()];
    missing_constraint.truth_sha256 = compute_truth_sha256(&missing_constraint.truth);
    assert_eq!(
        validate_handoff_for_resume(&missing_constraint, &db)
            .unwrap_err()
            .code(),
        "handoff_constraints_missing"
    );

    let mut wrong_goal = valid.clone();
    wrong_goal.truth.immutable_goal = "Different objective".into();
    wrong_goal.truth_sha256 = compute_truth_sha256(&wrong_goal.truth);
    assert_eq!(
        validate_handoff_for_resume(&wrong_goal, &db)
            .unwrap_err()
            .code(),
        "handoff_constraints_missing"
    );

    // 7. Unredacted secret injected into Layer B rejected (while SHAs remain allowed).
    let mut leaked_b = valid.clone();
    leaked_b.distilled = Some(DistilledContextLayer {
        open_risks: vec!["leaked ghp_1234567890abcdefghijklmnop".into()],
        ..Default::default()
    });
    assert_eq!(
        validate_handoff_for_resume(&leaked_b, &db)
            .unwrap_err()
            .code(),
        "secret_detected_in_input"
    );
}

#[test]
fn render_and_atomic_external_mirrors_write_cleanly_without_rendered_md_in_json() {
    let tmp = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo-home"));
    let mirror_dir = paths.orchestration_dir("proj-1", "run-1");
    let fake_repo = tmp.path().join("repo");
    fs::create_dir_all(&fake_repo).unwrap();

    // Generation handoff (succeeded + deterministic repeat rendering).
    let mut input = sample_build_input();
    input.distiller_status = DistillerStatus::Succeeded;
    input.raw_distilled = Some(DistilledContextLayer {
        key_decisions: vec!["Use pure Rust SHA-256".into()],
        dead_ends: vec!["Do not store rendered_md in DB".into()],
        open_risks: vec!["Hot memory overflow on huge constraints".into()],
        recommended_next_action: Some("Implement ms-2".into()),
    });
    let handoff = HandoffBuilder::build(input).unwrap();
    let md1 = render_handoff_md(&handoff);
    let md2 = render_handoff_md(&handoff);
    assert_eq!(md1, md2);
    assert!(md1.contains("## Layer A: Deterministic Truth"));
    assert!(md1.contains(&handoff.truth_sha256));
    assert!(md1.contains("## Layer B: Distilled Context"));
    assert!(md1.contains("Implement ms-2"));

    let (json_path, md_path) = write_generation_handoff_mirror(&mirror_dir, &handoff).unwrap();
    assert_eq!(
        json_path,
        mirror_dir.join("generations/gen-0002/handoff.json")
    );
    assert_eq!(md_path, mirror_dir.join("generations/gen-0002/handoff.md"));
    let json_text = fs::read_to_string(&json_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert!(parsed.get("rendered_md").is_none());
    assert_eq!(fs::read_to_string(&md_path).unwrap(), md1);

    // Degraded rendering shows notice cleanly.
    let mut deg_input = sample_build_input();
    deg_input.distiller_status = DistillerStatus::Degraded {
        reason: "distiller timed out".into(),
    };
    let deg = HandoffBuilder::build(deg_input).unwrap();
    let deg_md = render_handoff_md(&deg);
    assert!(deg_md.contains("degraded"));
    assert!(deg_md.contains("distiller timed out"));

    // Failover mirror is isolated under failovers/failover-<handoff_id>.md.
    let mut failover_input = sample_build_input();
    failover_input.id = "fo-99".into();
    failover_input.handoff_kind = HandoffKind::Failover;
    let failover = HandoffBuilder::build(failover_input).unwrap();
    let fo_path = write_failover_handoff_mirror(&mirror_dir, &failover).unwrap();
    assert_eq!(fo_path, mirror_dir.join("failovers/failover-fo-99.md"));
    assert!(fo_path.exists());

    // Plan and audit mirrors match exact spec paths and scrub secrets.
    let milestones = vec![MilestoneRecord {
        run_id: "run-1".into(),
        id: "ms-1".into(),
        seq_order: 1,
        title: "Foundation".into(),
        description: "Core types".into(),
        deps: vec![],
        execution_mode: MilestoneExecutionMode::SingleWorker,
        scope: "memory".into(),
        write_allowlist: vec!["crates/swarmoo-memory/**".into()],
        criteria: vec![],
        required_audit_layers: vec![AuditLayer::DeterministicRatchet],
        status: MilestoneStatus::Completed,
        protected_paths: vec![],
        allow_test_modification: false,
        ratchet_ids: vec![],
        audit_attempts: 1,
        audit_base_commit_sha: Some("0123456789abcdef0123456789abcdef01234567".into()),
        checkpoint_commit_sha: Some("abcdef0123456789abcdef0123456789abcdef01".into()),
        worktree_path: None,
        updated_at: 2,
    }];
    let plan_path = write_plan_mirror(&mirror_dir, "run-1", "Ship handoff", &milestones).unwrap();
    assert_eq!(plan_path, mirror_dir.join("plan.md"));
    assert!(fs::read_to_string(&plan_path).unwrap().contains("Foundation"));

    let verdicts = vec![AuditVerdict {
        id: "v-1".into(),
        run_id: "run-1".into(),
        milestone_scope: "ms-1".into(),
        audit_attempt: 1,
        layer: AuditLayer::DeterministicRatchet,
        snapshot: AuditSnapshotRef {
            audited_diff_digest: "b".repeat(64),
            audited_base_commit_sha: None,
            audit_config_version: 1,
        },
        superseded: false,
        auditor_run_id: None,
        auditor_engine: None,
        approved: true,
        winner_candidate: None,
        summary: "All tests pass; token=sk-1234567890abcdefghij".into(),
        findings: vec![],
        evidence_json: serde_json::json!({}),
        created_at: 3,
    }];
    let audit_path = write_audit_mirror(&mirror_dir, "ms-1", 1, &verdicts).unwrap();
    assert_eq!(audit_path, mirror_dir.join("audits/ms-ms-1-attempt-1.md"));
    let audit_md = fs::read_to_string(&audit_path).unwrap();
    assert!(audit_md.contains("All tests pass"));
    assert!(!audit_md.contains("sk-1234567890abcdefghij"));

    // Path traversal rejected.
    let err = write_audit_mirror(&mirror_dir, "../escape", 1, &verdicts).unwrap_err();
    assert_eq!(err.code(), Some("path_traversal"));

    // Fake repo remains completely untouched; no leftover temp files.
    assert!(fs::read_dir(&fake_repo).unwrap().next().is_none());
    for entry in fs::read_dir(mirror_dir.join("generations/gen-0002")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp"), "unexpected temp file: {name}");
    }
}

fn sample_bundle() -> ResolvedCapabilityBundle {
    ResolvedCapabilityBundle {
        bundle_hash: "c".repeat(64),
        prompt_id: "worker".into(),
        prompt_version: 1,
        prompt_layer: AssetLayer::Builtin,
        prompt_body: "# Worker\nExecute minimal verified changes.".into(),
        always_skills: vec![ResolvedSkillEntry {
            id: "big-always".into(),
            layer: AssetLayer::Project,
            version: 1,
            mode: SkillActivationMode::Always,
            description: "Large always skill".into(),
            stripped_body: "always-rule keep checks green\n".repeat(400),
            root_dir: None,
        }],
        on_demand_skills: vec![ResolvedSkillEntry {
            id: "verify-diff".into(),
            layer: AssetLayer::Builtin,
            version: 1,
            mode: SkillActivationMode::OnDemand,
            description: "Verify changed files against spec and contracts.".into(),
            stripped_body: "unused".into(),
            root_dir: None,
        }],
        effective_lane: RiskLane::Standard,
        ratchets: vec![],
        policy: EnforcedRunPolicy {
            model_slot: ModelSlot::Coder,
            read_only: false,
            allowed_swarmoo_tools: vec!["skill_read".into()],
        },
    }
}

#[test]
fn hot_memory_projects_handoff_at_priority_0_preserves_floors_and_rejects_overflow() {
    assert_eq!(HOT_TOKEN_BUDGET, 2_500);
    assert_eq!(ORCHESTRATION_HOT_TOKEN_BUDGET, 3_200);

    let bundle = sample_bundle();
    let bundle_input = BundleHotMemoryInput {
        bundle: &bundle,
        assignment_lines: vec!["milestone: ms-2".into()],
        project_constraints: vec!["Keep diffs small".into()],
        blackboard_pointers: vec!["project:p1/spec/orch@v1".into()],
    };

    // Non-orchestration compilation stays completely unchanged (no Priority-0 header).
    let plain = compile_hot_memory(&bundle_input, HOT_TOKEN_BUDGET);
    assert!(!plain.contains("## Generation Handoff"));
    assert!(plain.starts_with("## Role Prompt"));
    assert!(estimate_tokens(&plain) <= HOT_TOKEN_BUDGET);

    // Orchestration handoff projection pins Priority 0 above Role Prompt & Skills,
    // summarizes oversized historical ID lists with pointer, and preserves floors.
    let mut input = sample_build_input();
    input.completed_milestone_ids = (0..120).map(|i| format!("ms-done-{i:03}")).collect();
    input.distiller_status = DistillerStatus::Succeeded;
    input.distiller_max_tokens = 600;
    input.raw_distilled = Some(DistilledContextLayer {
        key_decisions: vec!["decision-alpha: keep pure Rust sha256".into()],
        dead_ends: vec!["dead-end-beta: avoid rendered_md column".into()],
        open_risks: vec!["risk-gamma: watch hot budget".into()],
        recommended_next_action: Some("Execute ms-2 tests".into()),
    });
    let handoff = HandoffBuilder::build(input).unwrap();

    let compiled = compile_hot_memory_with_handoff(
        &HandoffHotMemoryInput {
            bundle_input: &bundle_input,
            handoff: &handoff,
            active_milestone_id: Some("ms-2"),
        },
        ORCHESTRATION_HOT_TOKEN_BUDGET,
    )
    .expect("normal handoff must fit within 3200 tokens");

    assert!(estimate_tokens(&compiled) <= ORCHESTRATION_HOT_TOKEN_BUDGET);
    let p0_pos = compiled.find("## Generation Handoff").unwrap();
    let role_pos = compiled.find("## Role Prompt").unwrap();
    assert!(p0_pos < role_pos);
    assert!(compiled.contains("Ship dual-layer handoff safely"));
    assert!(compiled.contains("Preserve write_allowlist"));
    assert!(compiled.contains("ho-0001"));
    assert!(compiled.contains("orchestration_handoff_get"));
    assert!(compiled.contains("ms-2"));
    assert!(compiled.contains("120/121"));
    assert!(compiled.contains("fedcba9876543210fedcba9876543210fedcba98"));
    assert!(compiled.contains("Execute ms-2 tests"));
    assert!(compiled.contains("verify-diff@v1"));
    assert!(compiled.contains("project:p1/spec/orch@v1"));

    // Oversized mandatory constraints fail with constraints_exceed_hot_budget
    // rather than truncating constraints or falling back to a handoff-less prompt.
    let mut overflow_input = sample_build_input();
    overflow_input.hard_constraints = (0..180)
        .map(|i| {
            format!(
                "mandatory-constraint-{i:03}: never remove or violate invariant number {i} across all modules"
            )
        })
        .collect();
    let overflow_handoff = HandoffBuilder::build(overflow_input).unwrap();
    let err = compile_hot_memory_with_handoff(
        &HandoffHotMemoryInput {
            bundle_input: &bundle_input,
            handoff: &overflow_handoff,
            active_milestone_id: Some("ms-2"),
        },
        ORCHESTRATION_HOT_TOKEN_BUDGET,
    )
    .unwrap_err();
    assert_eq!(err.code(), Some("constraints_exceed_hot_budget"));
    assert!(matches!(err, MemoryError::ConstraintsExceedHotBudget { .. }));
}
