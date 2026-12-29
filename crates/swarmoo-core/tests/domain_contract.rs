use std::path::PathBuf;
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec,
    BotState, CapabilityBinding, CapabilityKind, ChatMessage, Config, ConfigPatch,
    DEFAULT_LIST_LIMIT, EngineKind, EventStatus, FindingAdjudication, InboxCategory, InboxItem,
    InboxNew, InboxScope, InboxStatus, JrpgTheme, LedgerBucket, LedgerSummary, Locale, MemoryTier,
    ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER, PowCommandResult, PowEvidence,
    Project, ProjectSpec, QuotaSnapshot, QuotaWindow, RatchetResult, RatchetSpec,
    RemoteStatus, RequestContext, ReviewFinding, ReviewReport, ReviewSeverity, RiskLane,
    SafetyMode, ScheduledEvent, ScopeLeaseRecord, SearchHit, SkillActivationMode,
    SkillBindingEntry, SkillScriptTrust, SkillTelemetryRecord, TaskExecutionMode, TaskSpec,
    TaskStatus, VersionPin, WorkerRunRecord, WorkerRunRole, WorkerRunStatus, WorkspaceSnapshot,
    validate_review_findings,
};

#[test]
fn priority_hierarchy_matches_locked_contract() {
    assert_eq!(PRIORITY_HUMAN, 100);
    assert_eq!(PRIORITY_ADMIN, 50);
    assert_eq!(PRIORITY_WORKER, 10);
    assert!(PRIORITY_HUMAN > PRIORITY_ADMIN);
    assert!(PRIORITY_ADMIN > PRIORITY_WORKER);
    assert_eq!(DEFAULT_LIST_LIMIT, 20);
}

#[test]
fn core_enums_round_trip_and_bot_role_rejects_human() {
    let roles = [
        BotRole::Admin,
        BotRole::Planner,
        BotRole::Worker,
        BotRole::Reviewer,
    ];
    for role in roles {
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(serde_json::from_str::<BotRole>(&json).unwrap(), role);
    }
    assert!(
        serde_json::from_str::<BotRole>("\"human\"").is_err(),
        "BotRole::Human must be rejected in clean break"
    );

    assert_eq!(BotRole::Admin.default_model_slot(), ModelSlot::Planner);
    assert_eq!(BotRole::Planner.default_model_slot(), ModelSlot::Planner);
    assert_eq!(BotRole::Worker.default_model_slot(), ModelSlot::Coder);
    assert_eq!(BotRole::Reviewer.default_model_slot(), ModelSlot::Reviewer);

    assert!(!BotRole::Admin.is_read_only());
    assert!(BotRole::Planner.is_read_only());
    assert!(!BotRole::Worker.is_read_only());
    assert!(BotRole::Reviewer.is_read_only());

    assert!(!BotRole::Admin.default_bare_profile());
    assert!(!BotRole::Planner.default_bare_profile());
    assert!(BotRole::Worker.default_bare_profile());
    assert!(BotRole::Reviewer.default_bare_profile());

    assert!(!BotRole::Admin.uses_worktree());
    assert!(!BotRole::Planner.uses_worktree());
    assert!(BotRole::Worker.uses_worktree());
    assert!(!BotRole::Reviewer.uses_worktree());

    assert_eq!(BotRole::Admin.priority(), PRIORITY_ADMIN);
    assert_eq!(BotRole::Planner.priority(), PRIORITY_WORKER);
    assert_eq!(BotRole::Worker.priority(), PRIORITY_WORKER);
    assert_eq!(BotRole::Reviewer.priority(), PRIORITY_WORKER);

    // RiskLane severity ordering: Fast < Standard < Full.
    assert!(RiskLane::Fast < RiskLane::Standard);
    assert!(RiskLane::Standard < RiskLane::Full);
    assert_eq!(RiskLane::default(), RiskLane::Standard);
    assert_eq!(TaskExecutionMode::default(), TaskExecutionMode::Single);

    let task_statuses = [
        TaskStatus::Blocked,
        TaskStatus::Pending,
        TaskStatus::InProgress,
        TaskStatus::Ratcheting,
        TaskStatus::ReadyForReview,
        TaskStatus::Reviewing,
        TaskStatus::Rework,
        TaskStatus::RaceJudging,
        TaskStatus::Done,
        TaskStatus::Escalated,
    ];
    for st in task_statuses {
        let json = serde_json::to_string(&st).unwrap();
        assert_eq!(serde_json::from_str::<TaskStatus>(&json).unwrap(), st);
    }

    let states = [
        BotState::Idle,
        BotState::Thinking,
        BotState::Coding,
        BotState::Running,
        BotState::Communicating,
        BotState::Reviewing,
        BotState::WaitingHuman,
        BotState::Done,
        BotState::Error,
        BotState::Sleeping,
    ];
    assert_eq!(states.len(), 10);
    for state in states {
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<BotState>(&json).unwrap(), state);
    }

    assert!(EngineKind::ClaudeCode.is_tier1());
    assert!(EngineKind::Codex.is_tier1());
    assert!(EngineKind::Agy.is_tier1());
    assert!(!EngineKind::OpenCode.is_tier1());
    assert!(!EngineKind::Pi.is_tier1());
    assert!(!EngineKind::DshTui.is_tier1());

    for engine in [
        EngineKind::ClaudeCode,
        EngineKind::Codex,
        EngineKind::Agy,
        EngineKind::OpenCode,
        EngineKind::Pi,
        EngineKind::DshTui,
    ] {
        let json = serde_json::to_string(&engine).unwrap();
        assert_eq!(serde_json::from_str::<EngineKind>(&json).unwrap(), engine);
    }

    for mode in [SafetyMode::Tiered, SafetyMode::Yolo] {
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(serde_json::from_str::<SafetyMode>(&json).unwrap(), mode);
    }

    for slot in [
        ModelSlot::Planner,
        ModelSlot::Coder,
        ModelSlot::Reviewer,
        ModelSlot::AutomationSummarizer,
    ] {
        let json = serde_json::to_string(&slot).unwrap();
        assert_eq!(serde_json::from_str::<ModelSlot>(&json).unwrap(), slot);
    }

    for theme in [
        JrpgTheme::HeroesDemonLord,
        JrpgTheme::Office,
        JrpgTheme::Classroom,
    ] {
        let json = serde_json::to_string(&theme).unwrap();
        assert_eq!(serde_json::from_str::<JrpgTheme>(&json).unwrap(), theme);
    }

    assert!(InboxCategory::Decision.is_user_facing());
    assert!(InboxCategory::Approval.is_user_facing());
    assert!(InboxCategory::Blocker.is_user_facing());
    assert!(InboxCategory::Deliverable.is_user_facing());
    assert!(!InboxCategory::Request.is_user_facing());
    assert!(!InboxCategory::Error.is_user_facing());
    assert!(!InboxCategory::Wake.is_user_facing());
}

#[test]
fn capability_binding_bind_op_request_context_and_review_validation_contract() {
    // BindOp collapsed strictly to Add and Disable.
    let add = BindOp::Add {
        mode: SkillActivationMode::Always,
        version: VersionPin::Pinned(2),
    };
    let add_json = serde_json::to_string(&add).unwrap();
    assert_eq!(serde_json::from_str::<BindOp>(&add_json).unwrap(), add);
    assert!(add_json.contains("\"op\":\"add\""));

    let disable = BindOp::Disable;
    let disable_json = serde_json::to_string(&disable).unwrap();
    assert_eq!(
        serde_json::from_str::<BindOp>(&disable_json).unwrap(),
        disable
    );
    assert_eq!(disable_json, r#"{"op":"disable"}"#);
    assert!(serde_json::from_str::<BindOp>(r#"{"op":"override","mode":"always"}"#).is_err());

    // CapabilityBinding defaults project_id to "" for global scope.
    let global_json = r#"{
        "id": "bind-1",
        "scope": { "scope_kind": "global" },
        "prompt_override": null,
        "updated_at": 1700000000
    }"#;
    let global_binding: CapabilityBinding = serde_json::from_str(global_json).unwrap();
    assert_eq!(global_binding.project_id, "");
    assert_eq!(global_binding.scope, BindingScope::Global);
    assert_eq!(global_binding.prompt_version, VersionPin::Latest);

    for kind in [
        CapabilityKind::Prompt,
        CapabilityKind::Skill,
        CapabilityKind::Scenario,
    ] {
        let j = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<CapabilityKind>(&j).unwrap(), kind);
    }
    assert!(AssetLayer::Builtin < AssetLayer::Global);
    assert!(AssetLayer::Global < AssetLayer::Project);
    assert_eq!(SkillScriptTrust::default(), SkillScriptTrust::Untrusted);

    // RequestContext maps human fallback cleanly to "human" with PRIORITY_HUMAN.
    let human_ctx = RequestContext {
        project_id: Some("proj-1".into()),
        bot_id: None,
        bundle_hash: Some("deadbeef".into()),
        allow_human_fallback: true,
    };
    let actor = human_ctx.resolve_actor(None, "sender_id").unwrap();
    assert_eq!(actor, "human");
    assert_eq!(
        human_ctx.resolve_actor_priority(&actor, None),
        PRIORITY_HUMAN
    );
    assert_eq!(
        human_ctx.resolve_inbox_priority(InboxScope::User, None),
        PRIORITY_ADMIN
    );
    assert_eq!(
        human_ctx.resolve_inbox_priority(InboxScope::Bot, None),
        PRIORITY_WORKER
    );
    assert_eq!(
        human_ctx.resolve_bb_namespace(None, None).unwrap(),
        "project:proj-1"
    );
    assert_eq!(
        human_ctx.resolve_bundle_hash(None).as_deref(),
        Some("deadbeef")
    );

    let bot_ctx = RequestContext {
        project_id: None,
        bot_id: None,
        bundle_hash: None,
        allow_human_fallback: false,
    };
    assert!(bot_ctx.resolve_actor(None, "sender_id").is_err());

    // Review finding validation enforces file + line >= 1 + rationale on Blocker only.
    assert!(validate_review_findings(&[
        ReviewFinding {
            severity: ReviewSeverity::Blocker,
            file: Some("src/lib.rs".into()),
            line: Some(42),
            rationale: "null deref on empty input".into(),
            adjudication: Some(FindingAdjudication::Accept),
            adjudication_note: None,
        },
        ReviewFinding {
            severity: ReviewSeverity::Nit,
            file: None,
            line: None,
            rationale: "consider renaming helper".into(),
            adjudication: None,
            adjudication_note: None,
        },
    ])
    .is_ok());
    assert!(validate_review_findings(&[ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: None,
        line: Some(1),
        rationale: "missing file".into(),
        adjudication: None,
        adjudication_note: None,
    }])
    .is_err());
    assert!(validate_review_findings(&[ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: Some("src/lib.rs".into()),
        line: Some(0),
        rationale: "line zero invalid".into(),
        adjudication: None,
        adjudication_note: None,
    }])
    .is_err());
    assert!(validate_review_findings(&[ReviewFinding {
        severity: ReviewSeverity::Nit,
        file: None,
        line: None,
        rationale: "   ".into(),
        adjudication: None,
        adjudication_note: None,
    }])
    .is_err());
}

#[test]
fn six_core_entities_and_canonical_dtos_round_trip() {
    let project = Project {
        id: "proj-1".into(),
        name: "Swarmoo".into(),
        primary_repo_path: PathBuf::from("/repo"),
        readonly_repos: vec![PathBuf::from("/ref")],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::HeroesDemonLord,
        template_source: Some("starter.zip".into()),
        config_json: serde_json::json!({ "sleepytoken": { "enabled": false } }),
    };
    assert_eq!(
        serde_json::from_str::<Project>(&serde_json::to_string(&project).unwrap()).unwrap(),
        project
    );

    let bot = Bot {
        id: "bot-1".into(),
        project_id: "proj-1".into(),
        nickname: "Alice".into(),
        avatar_id: "hero-01".into(),
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        model_slot: ModelSlot::Coder,
        safety_mode: Some(SafetyMode::Tiered),
        account_profile: Some("default".into()),
        mcp_enabled: true,
        state: BotState::Coding,
        worktree_path: Some(PathBuf::from("/wt/task-1")),
        bare_profile: true,
    };
    assert_eq!(
        serde_json::from_str::<Bot>(&serde_json::to_string(&bot).unwrap()).unwrap(),
        bot
    );

    let chat = ChatMessage {
        id: "msg-1".into(),
        project_id: "proj-1".into(),
        channel_id: "swarm:task-1".into(),
        sender_bot_id: "human".into(),
        priority: PRIORITY_HUMAN,
        content: "@Alice check tests".into(),
        created_at: 1_700_000_000,
    };
    assert_eq!(
        serde_json::from_str::<ChatMessage>(&serde_json::to_string(&chat).unwrap()).unwrap(),
        chat
    );

    let inbox = InboxItem {
        id: "inb-1".into(),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some("proj-1".into()),
        category: InboxCategory::Approval,
        status: InboxStatus::Pending,
        payload_json: r#"{"cmd":"git push"}"#.into(),
        pow_evidence_json: None,
        priority: PRIORITY_ADMIN,
        created_at: 1_700_000_001,
    };
    assert_eq!(
        serde_json::from_str::<InboxItem>(&serde_json::to_string(&inbox).unwrap()).unwrap(),
        inbox
    );

    let entry = BlackboardEntry {
        namespace: "project:proj-1".into(),
        key: "decision/arch".into(),
        version: 3,
        value_json: r#"{"ok":true}"#.into(),
        updated_by: "bot-1".into(),
        updated_at: 1_700_000_002,
    };
    assert_eq!(
        serde_json::from_str::<BlackboardEntry>(&serde_json::to_string(&entry).unwrap()).unwrap(),
        entry
    );

    let run = WorkerRunRecord {
        id: "run-1".into(),
        project_id: "proj-1".into(),
        task_id: "task-1".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: Some("gpt-6.2-sol".into()),
        effort: Some("low".into()),
        cli_session_id: Some("thr-123".into()),
        worktree_path: PathBuf::from("/wt/task-1"),
        branch: Some("feat/core".into()),
        bundle_hash: "abc123".into(),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 100,
        output_tokens: 50,
        fallback_warning: None,
        error_summary: None,
        started_at: 1_700_000_003,
        finished_at: None,
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    };
    let lease = ScopeLeaseRecord {
        lease_id: "lease-1".into(),
        project_id: "proj-1".into(),
        task_id: "task-1".into(),
        holder_run_id: "run-1".into(),
        scope: "core".into(),
        write_allowlist: vec!["crates/swarmoo-core/**".into()],
        acquired_at: 1_700_000_003,
    };

    let task = BlackboardTask {
        id: "task-1".into(),
        project_id: "proj-1".into(),
        swarm_id: Some("swarm-1".into()),
        title: "Bootstrap core".into(),
        description: "v2 domain".into(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "core".into(),
        write_allowlist: vec!["crates/swarmoo-core/**".into()],
        scenarios: vec!["feature-standard".into()],
        prompt_override: None,
        skill_ops: vec![SkillBindingEntry {
            skill_id: "tdd-seam".into(),
            op: BindOp::Add {
                mode: SkillActivationMode::OnDemand,
                version: VersionPin::Latest,
            },
        }],
        ratchets: vec![RatchetSpec {
            id: "unit".into(),
            command: "cargo".into(),
            args: vec!["test".into()],
            timeout_secs: 300,
            working_subdir: None,
        }],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec!["run-1".into()],
        winner_run_id: None,
        resolved_bundle_hash: Some("abc123".into()),
        assignee_bot_id: Some("bot-1".into()),
        branch: Some("feat/core".into()),
        status: TaskStatus::ReadyForReview,
        pow_status: Some("verified".into()),
        pow_evidence_json: Some("{}".into()),
        review_rounds: 1,
        ratchet_attempts: 1,
        review_reports: vec![ReviewReport {
            round: 1,
            reviewer_run_id: "run-rev-1".into(),
            reviewer_engine: EngineKind::ClaudeCode,
            is_final_audit: false,
            winner_candidate: None,
            approved: true,
            summary: "clean".into(),
            findings: vec![],
            created_at: 1_700_000_010,
        }],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    };
    assert_eq!(
        serde_json::from_str::<BlackboardTask>(&serde_json::to_string(&task).unwrap()).unwrap(),
        task
    );

    let event = ScheduledEvent {
        id: "evt-1".into(),
        dedup_key: "wake:bot-1:1".into(),
        kind: "wake".into(),
        target_bot_id: Some("bot-1".into()),
        priority: PRIORITY_WORKER,
        payload_json: "{}".into(),
        attempts: 1,
        next_retry_at: 1_700_000_010,
        status: EventStatus::Pending,
        created_at: 1_700_000_003,
    };
    assert_eq!(
        serde_json::from_str::<ScheduledEvent>(&serde_json::to_string(&event).unwrap()).unwrap(),
        event
    );

    let snapshot = WorkspaceSnapshot {
        projects: vec![project],
        bots: vec![bot],
        tasks: vec![task],
        user_inbox: vec![inbox],
        active_runs: vec![run],
        scope_leases: vec![lease],
        orchestrations: vec![],
        quota: QuotaSnapshot {
            captured_at: 1_700_000_004,
            windows: vec![QuotaWindow {
                engine: EngineKind::Codex,
                account_profile: None,
                window: "5h".into(),
                remaining_pct: 64.5,
                resets_at_epoch_secs: Some(1_700_003_600),
                rate_limited: false,
                source: "fixture".into(),
            }],
            blocked_engines: vec![],
        },
        ledger: LedgerSummary {
            total_turns: 4,
            total_duration_ms: 1200,
            breaker_trips: 0,
            by_project: vec![LedgerBucket {
                key: "proj-1".into(),
                turns: 4,
                duration_ms: 1200,
                breaker_trips: 0,
            }],
            by_bot: vec![],
            by_slot: vec![],
        },
        remote: RemoteStatus {
            enabled: false,
            lan_url: None,
            tunnel_url: None,
            bookmark_signature_hex: None,
            last_error: None,
        },
        config: Config::default(),
    };
    assert_eq!(
        serde_json::from_str::<WorkspaceSnapshot>(&serde_json::to_string(&snapshot).unwrap())
            .unwrap(),
        snapshot
    );

    // Back-compat deserialization of older PowEvidence without `ratchets`.
    let old_pow: PowEvidence =
        serde_json::from_str(r#"{"commands":[],"diff_stat":"1 file","notes":null}"#).unwrap();
    assert!(old_pow.ratchets.is_empty());

    let _ = (
        ProjectSpec {
            id: None,
            name: "p".into(),
            primary_repo_path: PathBuf::from("/p"),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        },
        BotSpawnSpec {
            id: None,
            project_id: "proj-1".into(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::ClaudeCode,
            role: BotRole::Admin,
            model_slot: ModelSlot::Planner,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: false,
            worktree_slug: None,
            branch: None,
        },
        InboxNew {
            scope: InboxScope::Bot,
            target_bot_id: Some("bot-1".into()),
            project_id: Some("proj-1".into()),
            sender_bot_id: None,
            category: InboxCategory::Wake,
            payload_json: "{}".into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        },
        TaskSpec {
            id: None,
            project_id: "proj-1".into(),
            swarm_id: None,
            title: "t".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scope: None,
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            actor_id: None,
            branch: None,
            status: Some(TaskStatus::Pending),
        },
        PowEvidence {
            commands: vec![PowCommandResult {
                command: "cargo test".into(),
                exit_code: 0,
                summary: "ok".into(),
            }],
            diff_stat: "1 file changed".into(),
            notes: None,
            ratchets: vec![RatchetResult {
                ratchet_id: "unit".into(),
                command: "cargo test".into(),
                exit_code: 0,
                timed_out: false,
                duration_ms: 42,
                summary: "ok".into(),
                verified_by_daemon: true,
            }],
        },
        SkillTelemetryRecord {
            skill_id: "tdd-seam".into(),
            hit_count: 3,
            last_used_at: Some(1_700_000_010),
            last_caller_id: Some("run-1".into()),
        },
        ConfigPatch {
            locale: Some(Locale::Zh),
            ..Default::default()
        },
        SearchHit {
            id: "mem-1".into(),
            tier: MemoryTier::Warm,
            ref_key: "spec/1".into(),
            snippet: "hit".into(),
            score: 1.5,
        },
    );
}
