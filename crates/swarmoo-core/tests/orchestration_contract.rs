use std::collections::BTreeSet;
use std::path::PathBuf;

use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, BlackboardTask, BudgetTopUp, CheckpointCommit,
    CompletionCriterion, DeterministicTruthLayer, DistilledContextLayer, DistillerStatus,
    EngineKind, FindingAdjudication, GenerationHandoff, HandoffKind, IpcClient, IpcEvent, IpcFrame,
    IpcListener, IpcRequest, IpcResponse, LandingStatus, MergePolicy, MilestoneExecutionMode,
    MilestoneRecord, MilestoneStatus, OrchestrationConfig, OrchestrationGenerationRecord,
    OrchestrationRunDetail, OrchestrationRunStatus, OrchestrationRunSummary,
    OrchestrationStartSpec, OrchestrationStrategy, OrchestrationStrategyInput, PauseReason,
    PlanProposal, ProposedRatchet, ProposedRatchetDraft, ProposedRatchetStatus, RatchetLedgerEntry,
    RatchetSpec, ReviewFinding, ReviewSeverity, StopReason, SwarmBusAck, SwarmBusKind,
    SwarmBusMessage, SwarmStallRecord, SwarmTaskSpec, TaskExecutionMode, TaskStatus,
    WorkerRunRecord, WorkerRunRole, WorkerRunStatus, WorkspaceSnapshot, read_frame,
    validate_audit_verdict, write_frame,
};

#[test]
fn goal_strategy_input_normalizes_to_teamwork_with_alias() {
    assert_eq!(
        OrchestrationStrategyInput::Boost.normalize(),
        (OrchestrationStrategy::Boost, None)
    );
    assert_eq!(
        OrchestrationStrategyInput::Swarm.normalize(),
        (OrchestrationStrategy::Swarm, None)
    );
    assert_eq!(
        OrchestrationStrategyInput::Teamwork.normalize(),
        (OrchestrationStrategy::Teamwork, None)
    );
    assert_eq!(
        OrchestrationStrategyInput::Goal.normalize(),
        (OrchestrationStrategy::Teamwork, Some("goal"))
    );

    let parsed: OrchestrationStrategyInput = serde_json::from_str("\"goal\"").unwrap();
    assert_eq!(parsed, OrchestrationStrategyInput::Goal);
}

#[test]
fn new_worker_run_roles_are_strictly_read_only_and_snake_case() {
    let ro_roles = [
        (WorkerRunRole::Planner, "\"planner\""),
        (WorkerRunRole::Challenger, "\"challenger\""),
        (WorkerRunRole::SpecAuditor, "\"spec_auditor\""),
        (WorkerRunRole::AdversarialAuditor, "\"adversarial_auditor\""),
        (WorkerRunRole::HandoffDistiller, "\"handoff_distiller\""),
        (WorkerRunRole::SpecialistReviewer, "\"specialist_reviewer\""),
        (WorkerRunRole::FinalReviewer, "\"final_reviewer\""),
    ];
    for (role, expected_json) in ro_roles {
        assert!(role.is_read_only(), "{role:?} must be read-only");
        assert_eq!(serde_json::to_string(&role).unwrap(), expected_json);
    }
    for rw_role in [
        WorkerRunRole::Implementer,
        WorkerRunRole::RaceCandidateA,
        WorkerRunRole::RaceCandidateB,
    ] {
        assert!(!rw_role.is_read_only(), "{rw_role:?} must be read-write");
    }
}

#[test]
fn completion_criterion_round_trips_and_rejects_removed_duplicate_variants() {
    let criteria = vec![
        CompletionCriterion::RatchetPass {
            ratchet_id: "cargo-test".into(),
        },
        CompletionCriterion::FileExists {
            path: "src/lib.rs".into(),
        },
        CompletionCriterion::FileMatchesRegex {
            path: "README.md".into(),
            pattern: "^# Swarmoo".into(),
            must_match: true,
        },
        CompletionCriterion::JsonPathEquals {
            path: "config.json".into(),
            pointer: "/version".into(),
            expected: serde_json::json!(3),
        },
        CompletionCriterion::BlackboardKeyPresent {
            key: "spec:v1".into(),
            min_version: Some(2),
        },
        CompletionCriterion::CleanGitStatus,
        CompletionCriterion::MaxDiffLines { max_lines: 200 },
    ];
    let json = serde_json::to_string(&criteria).unwrap();
    let decoded: Vec<CompletionCriterion> = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, criteria);

    assert!(
        serde_json::from_str::<CompletionCriterion>(
            r#"{"kind":"command_exit_zero","command":"echo hi"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<CompletionCriterion>(
            r#"{"kind":"no_protected_path_modified","paths":["Cargo.toml"]}"#
        )
        .is_err()
    );
}

#[test]
fn legacy_blackboard_task_worker_run_and_snapshot_deserialize_with_defaults() {
    let task_json = serde_json::json!({
        "id": "t-1",
        "project_id": "p-1",
        "swarm_id": null,
        "title": "Legacy task",
        "status": "pending"
    });
    let task: BlackboardTask = serde_json::from_value(task_json).unwrap();
    assert_eq!(task.orchestration_run_id, None);
    assert_eq!(task.milestone_id, None);
    assert_eq!(task.local_task_id, None);
    assert!(task.criteria.is_empty());
    assert_eq!(task.execution_mode, TaskExecutionMode::Single);
    assert_eq!(task.status, TaskStatus::Pending);

    let run_json = serde_json::json!({
        "id": "r-1",
        "project_id": "p-1",
        "task_id": "t-1",
        "parent_run_id": null,
        "attempt": 1,
        "role": "implementer",
        "engine": "codex",
        "model": null,
        "effort": null,
        "cli_session_id": null,
        "worktree_path": "/wt/t-1",
        "branch": null,
        "bundle_hash": "hash",
        "read_only": false,
        "status": "running",
        "exit_code": null,
        "input_tokens": 0,
        "output_tokens": 0,
        "fallback_warning": null,
        "error_summary": null,
        "started_at": 100,
        "finished_at": null
    });
    let run: WorkerRunRecord = serde_json::from_value(run_json).unwrap();
    assert_eq!(run.orchestration_run_id, None);
    assert_eq!(run.milestone_id, None);
    assert_eq!(run.generation, None);

    let snap_json = serde_json::json!({
        "projects": [],
        "bots": [],
        "tasks": [],
        "user_inbox": [],
        "quota": { "captured_at": 0, "windows": [], "blocked_engines": [] },
        "ledger": { "total_turns": 0, "total_duration_ms": 0, "breaker_trips": 0, "by_project": [], "by_bot": [], "by_slot": [] },
        "remote": { "enabled": false, "lan_url": null, "tunnel_url": null, "bookmark_signature_hex": null, "last_error": null },
        "config": serde_json::to_value(swarmoo_core::Config::default()).unwrap()
    });
    let snap: WorkspaceSnapshot = serde_json::from_value(snap_json).unwrap();
    assert!(snap.orchestrations.is_empty());
}

#[test]
fn orchestration_dtos_round_trip_json() {
    let summary = OrchestrationRunSummary {
        id: "orch-1".into(),
        project_id: "proj-1".into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: "Ship orchestration core".into(),
        status: OrchestrationRunStatus::Paused,
        paused_from_status: Some(OrchestrationRunStatus::Running),
        pause_reason: Some(PauseReason::QuotaExhausted {
            resume_after_epoch_secs: Some(1_700_000_999),
        }),
        stop_reason: Some(StopReason::MaxGenerationsReached),
        branch: Some("swarmoo/orch/orch-1".into()),
        landing_status: Some(LandingStatus::FallbackKeepBranch {
            branch: "swarmoo/orch/orch-1".into(),
            reason: "base repo dirty".into(),
        }),
        current_round: 2,
        current_generation: 3,
        milestones_completed: 1,
        milestones_total: 2,
        total_input_tokens: 12_000,
        total_output_tokens: 4_000,
        created_at: 10,
        updated_at: 20,
        finished_at: None,
    };

    let detail = OrchestrationRunDetail {
        summary: summary.clone(),
        constraints: vec!["Preserve public API".into()],
        paused_cursor_json: Some(serde_json::json!({ "milestone_id": "ms-1" })),
        audit_config_version: 2,
        config: OrchestrationConfig::default(),
        base_commit_sha: Some("a".repeat(40)),
        best_verified_commit_sha: Some("b".repeat(40)),
        consecutive_plateau_rounds: 1,
        last_diff_digest: Some("c".repeat(64)),
        external_artifacts_dir: Some(PathBuf::from("/tmp/orch-1")),
        milestones: vec![MilestoneRecord {
            run_id: "orch-1".into(),
            id: "ms-1".into(),
            seq_order: 1,
            title: "Core".into(),
            description: "Types".into(),
            deps: vec![],
            execution_mode: MilestoneExecutionMode::SingleWorker,
            scope: "core".into(),
            write_allowlist: vec!["crates/swarmoo-core/**".into()],
            protected_paths: vec!["Cargo.lock".into()],
            allow_test_modification: false,
            required_audit_layers: vec![
                AuditLayer::DeterministicRatchet,
                AuditLayer::SpecConformance,
                AuditLayer::AdversarialAudit,
            ],
            criteria: vec![CompletionCriterion::CleanGitStatus],
            ratchet_ids: vec!["unit".into()],
            status: MilestoneStatus::Auditing,
            audit_attempts: 1,
            audit_base_commit_sha: Some("a".repeat(40)),
            checkpoint_commit_sha: None,
            worktree_path: None,
            updated_at: 20,
        }],
        generations: vec![OrchestrationGenerationRecord {
            run_id: "orch-1".into(),
            generation: 1,
            milestone_id: Some("ms-1".into()),
            trigger_reason: "initial".into(),
            turns_executed: 5,
            no_progress_streak: 0,
            input_tokens: 1000,
            output_tokens: 500,
            started_at: 10,
            ended_at: Some(15),
        }],
        latest_handoff: Some(GenerationHandoff {
            id: "ho-1".into(),
            run_id: "orch-1".into(),
            generation_from: 1,
            generation_to: 2,
            handoff_kind: HandoffKind::GenerationRotation,
            format_version: 1,
            truth: DeterministicTruthLayer {
                format_version: 1,
                run_id: "orch-1".into(),
                generation_from: 1,
                generation_to: 2,
                handoff_kind: HandoffKind::GenerationRotation,
                immutable_goal: "Ship".into(),
                hard_constraints: vec!["No secrets".into()],
                completed_milestone_ids: BTreeSet::from(["ms-0".into()]),
                completed_task_ids: BTreeSet::new(),
                remaining_milestone_ids: BTreeSet::from(["ms-1".into()]),
                remaining_task_ids: BTreeSet::new(),
                branch: Some("swarmoo/orch/orch-1".into()),
                base_commit_sha: Some("a".repeat(40)),
                head_commit_sha: Some("b".repeat(40)),
                checkpoint_commits: vec![CheckpointCommit {
                    milestone_id: "ms-0".into(),
                    commit_sha: "b".repeat(40),
                }],
                git_diff_stat: "1 file changed".into(),
                diff_digest: "d".repeat(64),
                ratchet_ledger: vec![RatchetLedgerEntry {
                    id: "unit".into(),
                    kind: "ratchet".into(),
                    passed: true,
                    summary: "ok".into(),
                    verified_by_daemon: true,
                }],
                audit_ledger: vec![],
            },
            truth_sha256: "e".repeat(64),
            distilled: Some(DistilledContextLayer {
                key_decisions: vec!["Use unified engine".into()],
                dead_ends: vec![],
                open_risks: vec![],
                recommended_next_action: Some("Audit ms-1".into()),
            }),
            distiller_status: DistillerStatus::Degraded {
                reason: "timeout".into(),
            },
            created_at: 18,
        }),
        audit_verdicts: vec![AuditVerdict {
            id: "av-1".into(),
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::SpecConformance,
            snapshot: AuditSnapshotRef {
                audited_diff_digest: "c".repeat(64),
                audited_base_commit_sha: Some("a".repeat(40)),
                audit_config_version: 2,
            },
            superseded: false,
            auditor_run_id: Some("wr-2".into()),
            auditor_engine: Some(EngineKind::Agy),
            approved: false,
            winner_candidate: None,
            summary: "missing field".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: Some("src/lib.rs".into()),
                line: Some(12),
                rationale: "missing export".into(),
                adjudication: Some(FindingAdjudication::Accept),
                adjudication_note: None,
            }],
            evidence_json: serde_json::json!({}),
            created_at: 19,
        }],
        proposed_ratchets: vec![ProposedRatchet {
            id: "pr-1".into(),
            run_id: "orch-1".into(),
            milestone_id: Some("ms-1".into()),
            proposed_by_run_id: "wr-plan".into(),
            ratchet: RatchetSpec {
                id: "clippy".into(),
                command: "cargo".into(),
                args: vec!["clippy".into()],
                timeout_secs: 120,
                working_subdir: None,
            },
            rationale: "lint check".into(),
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: Some("ib-1".into()),
            resolved_by: None,
            resolved_at: None,
            created_at: 11,
        }],
        worker_runs: vec![],
    };

    assert_eq!(
        serde_json::from_str::<OrchestrationRunDetail>(&serde_json::to_string(&detail).unwrap())
            .unwrap(),
        detail
    );

    let start = OrchestrationStartSpec {
        project_id: "proj-1".into(),
        strategy: OrchestrationStrategyInput::Goal,
        objective: "Goal objective".into(),
        constraints: vec![],
        spec_key: None,
        criteria: vec![CompletionCriterion::CleanGitStatus],
        inline_ratchets: vec![],
        milestones: vec![],
        swarm_tasks: vec![SwarmTaskSpec {
            local_task_id: "t1".into(),
            title: "Task 1".into(),
            description: String::new(),
            deps: vec![],
            scope: None,
            write_allowlist: vec!["src/**".into()],
            lane: swarmoo_core::RiskLane::Fast,
            ratchets: vec![],
            criteria: vec![],
        }],
        config: OrchestrationConfig {
            merge_policy: MergePolicy::FastForwardBase,
            ..OrchestrationConfig::default()
        },
    };
    assert_eq!(
        serde_json::from_str::<OrchestrationStartSpec>(&serde_json::to_string(&start).unwrap())
            .unwrap(),
        start
    );

    let top_up = BudgetTopUp {
        extra_rounds: Some(2),
        extra_generations: Some(5),
        extra_audit_attempts: Some(1),
        extra_wall_clock_secs: Some(600),
        extra_tokens: Some(10_000),
    };
    assert_eq!(
        serde_json::from_str::<BudgetTopUp>(&serde_json::to_string(&top_up).unwrap()).unwrap(),
        top_up
    );

    let proposal = PlanProposal {
        milestones: vec![],
        proposed_ratchets: vec![ProposedRatchetDraft {
            milestone_id: None,
            ratchet: RatchetSpec {
                id: "fmt".into(),
                command: "cargo".into(),
                args: vec!["fmt".into(), "--check".into()],
                timeout_secs: 60,
                working_subdir: None,
            },
            rationale: "formatting".into(),
        }],
        summary: Some("initial plan".into()),
    };
    assert_eq!(
        serde_json::from_str::<PlanProposal>(&serde_json::to_string(&proposal).unwrap()).unwrap(),
        proposal
    );

    let bus_msg = SwarmBusMessage {
        run_id: "orch-1".into(),
        seq: 1,
        channel: "general".into(),
        sender_id: "wr-1".into(),
        kind: SwarmBusKind::Challenge,
        content: "check edge case".into(),
        mentions: vec!["wr-2".into()],
        reply_to_seq: None,
        requires_ack: SwarmBusKind::Challenge.default_requires_ack(),
        acked_by: vec![SwarmBusAck {
            actor_id: "wr-2".into(),
            acked_at: 21,
        }],
        created_at: 20,
    };
    assert_eq!(
        serde_json::from_str::<SwarmBusMessage>(&serde_json::to_string(&bus_msg).unwrap()).unwrap(),
        bus_msg
    );
    assert!(SwarmBusKind::Assign.default_requires_ack());
    assert!(SwarmBusKind::Handover.default_requires_ack());
    assert!(!SwarmBusKind::Progress.default_requires_ack());

    let stall = SwarmStallRecord {
        fingerprint: "fp-1".into(),
        run_id: "orch-1".into(),
        stall_kind: "unanswered_mention".into(),
        target_id: "wr-2".into(),
        trigger_ref: "seq:1".into(),
        nudge_count: 1,
        last_nudged_at: Some(200),
        escalated: false,
    };
    assert_eq!(
        serde_json::from_str::<SwarmStallRecord>(&serde_json::to_string(&stall).unwrap()).unwrap(),
        stall
    );

    assert_eq!(
        serde_json::from_value::<WorkerRunStatus>(serde_json::json!("running")).unwrap(),
        WorkerRunStatus::Running
    );
}

#[test]
fn validate_audit_verdict_enforces_blocker_rules() {
    let nit = ReviewFinding {
        severity: ReviewSeverity::Nit,
        file: None,
        line: None,
        rationale: "minor naming suggestion".into(),
        adjudication: None,
        adjudication_note: None,
    };
    let valid_blocker = ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: Some("src/core.rs".into()),
        line: Some(42),
        rationale: "unchecked state transition".into(),
        adjudication: None,
        adjudication_note: None,
    };
    let missing_file = ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: Some("   ".into()),
        line: Some(10),
        rationale: "bad".into(),
        adjudication: None,
        adjudication_note: None,
    };
    let zero_line = ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: Some("src/core.rs".into()),
        line: Some(0),
        rationale: "bad".into(),
        adjudication: None,
        adjudication_note: None,
    };

    assert!(validate_audit_verdict(true, &[]).is_ok());
    assert!(validate_audit_verdict(true, &[nit.clone()]).is_ok());
    assert!(validate_audit_verdict(false, &[valid_blocker]).is_ok());

    let err_no_blocker = validate_audit_verdict(false, &[]).unwrap_err();
    assert_eq!(err_no_blocker.code(), "invalid_rejection_without_blocker");

    let err_only_nit = validate_audit_verdict(false, &[nit]).unwrap_err();
    assert_eq!(err_only_nit.code(), "invalid_rejection_without_blocker");

    let err_missing_file = validate_audit_verdict(false, &[missing_file]).unwrap_err();
    assert_eq!(err_missing_file.code(), "invalid_blocker_finding");

    let err_zero_line = validate_audit_verdict(false, &[zero_line]).unwrap_err();
    assert_eq!(err_zero_line.code(), "invalid_blocker_finding");
}

#[test]
fn ipc_frame_request_omits_none_worker_token_and_round_trips_some() {
    let legacy = serde_json::json!({
        "Request": { "id": 7, "req": "Ping" }
    });
    let decoded: IpcFrame = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        decoded,
        IpcFrame::Request {
            id: 7,
            req: IpcRequest::Ping,
            worker_token: None,
        }
    );
    let encoded = serde_json::to_value(&decoded).unwrap();
    assert!(encoded["Request"].get("worker_token").is_none());

    let with_token = IpcFrame::Request {
        id: 8,
        req: IpcRequest::OrchestrationGet {
            run_id: "orch-1".into(),
        },
        worker_token: Some("tok-deadbeef".into()),
    };
    let round_tripped: IpcFrame =
        serde_json::from_str(&serde_json::to_string(&with_token).unwrap()).unwrap();
    assert_eq!(round_tripped, with_token);
}

#[test]
fn orchestration_ipc_requests_responses_and_events_round_trip_json() {
    let start_spec = OrchestrationStartSpec {
        project_id: "p1".into(),
        strategy: OrchestrationStrategyInput::Goal,
        objective: "Ship".into(),
        constraints: vec!["No leaks".into()],
        spec_key: None,
        criteria: vec![CompletionCriterion::CleanGitStatus],
        inline_ratchets: vec![],
        milestones: vec![],
        swarm_tasks: vec![],
        config: OrchestrationConfig::default(),
    };
    let requests = vec![
        IpcRequest::OrchestrationStart(start_spec),
        IpcRequest::OrchestrationList {
            project_id: Some("p1".into()),
            strategy: Some(OrchestrationStrategyInput::Goal),
            status: Some(OrchestrationRunStatus::Running),
            limit: Some(20),
        },
        IpcRequest::OrchestrationGet {
            run_id: "orch-1".into(),
        },
        IpcRequest::OrchestrationPause {
            run_id: "orch-1".into(),
            reason: Some("break".into()),
        },
        IpcRequest::OrchestrationResume {
            run_id: "orch-1".into(),
            steering_note: Some("continue".into()),
            add_constraints: vec!["Stay minimal".into()],
            budget_top_up: Some(BudgetTopUp::default()),
            retry_milestone_id: None,
        },
        IpcRequest::OrchestrationCancel {
            run_id: "orch-1".into(),
        },
        IpcRequest::OrchestrationRotate {
            run_id: "orch-1".into(),
            reason: Some("manual".into()),
        },
        IpcRequest::OrchestrationProposePlan {
            run_id: "orch-1".into(),
            proposal: PlanProposal::default(),
        },
        IpcRequest::OrchestrationApprovePlan {
            run_id: "orch-1".into(),
            approved: true,
            note: Some("lgtm".into()),
        },
        IpcRequest::OrchestrationApproveRatchet {
            run_id: "orch-1".into(),
            proposed_ratchet_id: "pr-1".into(),
            approved: false,
            note: Some("too broad".into()),
        },
        IpcRequest::OrchestrationAuditSubmit {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            layer: AuditLayer::SpecConformance,
            approved: true,
            summary: "ok".into(),
            findings: vec![],
            winner_candidate: None,
        },
        IpcRequest::OrchestrationAdjudicateFinding {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::AdversarialAudit,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("false positive".into()),
        },
        IpcRequest::OrchestrationHandoffGet {
            run_id: "orch-1".into(),
            generation: Some(2),
            handoff_id: None,
        },
        IpcRequest::SwarmBusPost {
            run_id: "orch-1".into(),
            channel: Some("core".into()),
            kind: SwarmBusKind::Progress,
            content: "slice done".into(),
            mentions: vec!["wr-2".into()],
            reply_to_seq: Some(1),
            requires_ack: Some(false),
        },
        IpcRequest::SwarmBusRead {
            run_id: "orch-1".into(),
            channel: None,
            since_seq: Some(0),
            limit: Some(50),
            mention_target: Some("wr-2".into()),
        },
        IpcRequest::SwarmBusAck {
            run_id: "orch-1".into(),
            seq: 1,
        },
        IpcRequest::WorkerRunList {
            project_id: Some("p1".into()),
            task_id: None,
            orchestration_run_id: Some("orch-1".into()),
            status: None,
            limit: Some(10),
        },
    ];
    for req in requests {
        let rt: IpcRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(rt, req);
    }

    let summary = OrchestrationRunSummary {
        id: "orch-1".into(),
        project_id: "p1".into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: "Ship".into(),
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        pause_reason: None,
        stop_reason: None,
        branch: None,
        landing_status: None,
        current_round: 0,
        current_generation: 1,
        milestones_completed: 0,
        milestones_total: 1,
        total_input_tokens: 0,
        total_output_tokens: 0,
        created_at: 1,
        updated_at: 1,
        finished_at: None,
    };
    let detail = OrchestrationRunDetail {
        summary: summary.clone(),
        constraints: vec![],
        paused_cursor_json: None,
        audit_config_version: 1,
        config: OrchestrationConfig::default(),
        base_commit_sha: None,
        best_verified_commit_sha: None,
        consecutive_plateau_rounds: 0,
        last_diff_digest: None,
        external_artifacts_dir: None,
        milestones: vec![],
        generations: vec![],
        latest_handoff: None,
        audit_verdicts: vec![],
        proposed_ratchets: vec![],
        worker_runs: vec![],
    };
    let bus_msg = SwarmBusMessage {
        run_id: "orch-1".into(),
        seq: 1,
        channel: "general".into(),
        sender_id: "daemon".into(),
        kind: SwarmBusKind::StallAlert,
        content: "wake up".into(),
        mentions: vec!["wr-1".into()],
        reply_to_seq: None,
        requires_ack: false,
        acked_by: vec![],
        created_at: 2,
    };
    let milestone = MilestoneRecord {
        run_id: "orch-1".into(),
        id: "ms-1".into(),
        seq_order: 1,
        title: "M1".into(),
        description: String::new(),
        deps: vec![],
        execution_mode: MilestoneExecutionMode::SingleWorker,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        protected_paths: vec![],
        allow_test_modification: false,
        required_audit_layers: vec![AuditLayer::DeterministicRatchet],
        criteria: vec![],
        ratchet_ids: vec![],
        status: MilestoneStatus::Running,
        audit_attempts: 0,
        audit_base_commit_sha: None,
        checkpoint_commit_sha: None,
        worktree_path: None,
        updated_at: 2,
    };
    let verdict = AuditVerdict {
        id: "av-1".into(),
        run_id: "orch-1".into(),
        milestone_scope: "ms-1".into(),
        audit_attempt: 1,
        layer: AuditLayer::DeterministicRatchet,
        snapshot: AuditSnapshotRef {
            audited_diff_digest: "d".repeat(64),
            audited_base_commit_sha: None,
            audit_config_version: 1,
        },
        superseded: false,
        auditor_run_id: None,
        auditor_engine: None,
        approved: true,
        winner_candidate: None,
        summary: "ok".into(),
        findings: vec![],
        evidence_json: serde_json::json!({}),
        created_at: 2,
    };
    let ratchet = ProposedRatchet {
        id: "pr-1".into(),
        run_id: "orch-1".into(),
        milestone_id: None,
        proposed_by_run_id: "wr-plan".into(),
        ratchet: RatchetSpec {
            id: "r1".into(),
            command: "cargo".into(),
            args: vec!["test".into()],
            timeout_secs: 60,
            working_subdir: None,
        },
        rationale: "verify".into(),
        status: ProposedRatchetStatus::PendingApproval,
        inbox_item_id: None,
        resolved_by: None,
        resolved_at: None,
        created_at: 2,
    };

    let responses = vec![
        IpcResponse::OrchestrationRun(detail),
        IpcResponse::OrchestrationRuns(vec![summary.clone()]),
        IpcResponse::GenerationHandoff(None),
        IpcResponse::AuditVerdict(verdict),
        IpcResponse::ProposedRatchet(ratchet),
        IpcResponse::SwarmBusMessage(bus_msg.clone()),
        IpcResponse::SwarmBusMessages(vec![bus_msg.clone()]),
    ];
    for resp in responses {
        let rt: IpcResponse =
            serde_json::from_str(&serde_json::to_string(&resp).unwrap()).unwrap();
        assert_eq!(rt, resp);
        assert!(resp.is_ok());
        let payload = resp.to_payload_json();
        assert!(
            matches!(resp, IpcResponse::GenerationHandoff(None))
                || payload != serde_json::Value::Null
        );
    }

    let events = vec![
        IpcEvent::OrchestrationUpdated(summary),
        IpcEvent::OrchestrationMilestoneUpdated {
            run_id: "orch-1".into(),
            milestone,
        },
        IpcEvent::OrchestrationGenerationRotated {
            run_id: "orch-1".into(),
            generation: 2,
            reason: "token_ratio".into(),
            handoff_id: "ho-1".into(),
        },
        IpcEvent::OrchestrationAuditRecorded {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            layer: AuditLayer::SpecConformance,
            attempt: 1,
            approved: true,
        },
        IpcEvent::SwarmBusMessageAdded(bus_msg),
    ];
    for ev in events {
        let rt: IpcEvent = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
        assert_eq!(rt, ev);
    }
}

#[tokio::test]
async fn ipc_client_request_with_token_sends_explicit_envelope_token() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("tok.sock");
    let listener = IpcListener::bind(&sock).await.unwrap();
    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let frame: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!(
            frame,
            IpcFrame::Request {
                id: 1,
                req: IpcRequest::Ping,
                worker_token: Some("explicit-worker-tok".into()),
            }
        );
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id: 1,
                resp: IpcResponse::ack("ok"),
            },
        )
        .await
        .unwrap();
    });

    let resp = IpcClient::request_with_token(&sock, &IpcRequest::Ping, Some("explicit-worker-tok"))
        .await
        .unwrap();
    assert_eq!(resp, IpcResponse::ack("ok"));
    server.await.unwrap();
}

#[tokio::test]
async fn helper_worker_token_env_sender() {
    let Ok(sock) = std::env::var("SWARMOO_TEST_WORKER_TOKEN_SOCK") else {
        return;
    };
    let resp = IpcClient::request(std::path::Path::new(&sock), &IpcRequest::Ping)
        .await
        .unwrap();
    assert_eq!(resp, IpcResponse::ack("env-ok"));
}

#[tokio::test]
async fn ipc_client_request_auto_attaches_worker_token_from_env() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("env-tok.sock");
    let listener = IpcListener::bind(&sock).await.unwrap();
    let exe = std::env::current_exe().unwrap();
    let sock_str = sock.to_string_lossy().into_owned();

    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let frame: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!(
            frame,
            IpcFrame::Request {
                id: 1,
                req: IpcRequest::Ping,
                worker_token: Some("env-secret-tok".into()),
            }
        );
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id: 1,
                resp: IpcResponse::ack("env-ok"),
            },
        )
        .await
        .unwrap();
    });

    let status = tokio::process::Command::new(exe)
        .args(["--exact", "helper_worker_token_env_sender"])
        .env("SWARMOO_TEST_WORKER_TOKEN_SOCK", sock_str)
        .env("SWARMOO_WORKER_TOKEN", "env-secret-tok")
        .status()
        .await
        .unwrap();
    assert!(status.success());
    server.await.unwrap();
}
