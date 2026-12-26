use std::path::PathBuf;
use swarmoo_core::{
    BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage, Config,
    ConfigPatch, EngineKind, EventStatus, InboxCategory, InboxItem, InboxNew, InboxScope,
    InboxStatus, JrpgTheme, LedgerBucket, LedgerSummary, Locale, MemoryTier, ModelSlot,
    PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER, PowCommandResult, PowEvidence,
    Project, ProjectSpec, PromptRecord, QuotaSnapshot, QuotaWindow, RemoteStatus, SafetyMode,
    ScheduledEvent, SearchHit, TaskSpec, TaskStatus, WorkspaceSnapshot,
};

#[test]
fn priority_hierarchy_matches_locked_contract() {
    assert_eq!(PRIORITY_HUMAN, 100);
    assert_eq!(PRIORITY_ADMIN, 50);
    assert_eq!(PRIORITY_WORKER, 10);
    assert!(PRIORITY_HUMAN > PRIORITY_ADMIN);
    assert!(PRIORITY_ADMIN > PRIORITY_WORKER);
}

#[test]
fn core_enums_round_trip_and_classify_tiers() {
    let roles = [
        BotRole::Human,
        BotRole::Admin,
        BotRole::Planner,
        BotRole::Worker,
        BotRole::Reviewer,
    ];
    for role in roles {
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(serde_json::from_str::<BotRole>(&json).unwrap(), role);
    }

    assert_eq!(BotRole::Admin.default_model_slot(), ModelSlot::Planner);
    assert_eq!(BotRole::Planner.default_model_slot(), ModelSlot::Planner);
    assert_eq!(BotRole::Worker.default_model_slot(), ModelSlot::Coder);
    assert_eq!(BotRole::Reviewer.default_model_slot(), ModelSlot::Reviewer);
    assert_eq!(BotRole::Human.default_model_slot(), ModelSlot::Coder);

    assert!(!BotRole::Admin.is_read_only());
    assert!(BotRole::Planner.is_read_only());
    assert!(!BotRole::Worker.is_read_only());
    assert!(BotRole::Reviewer.is_read_only());
    assert!(!BotRole::Human.is_read_only());

    assert!(!BotRole::Admin.default_bare_profile());
    assert!(!BotRole::Planner.default_bare_profile());
    assert!(BotRole::Worker.default_bare_profile());
    assert!(BotRole::Reviewer.default_bare_profile());
    assert!(!BotRole::Human.default_bare_profile());

    assert!(!BotRole::Admin.uses_worktree());
    assert!(!BotRole::Planner.uses_worktree());
    assert!(BotRole::Worker.uses_worktree());
    assert!(!BotRole::Reviewer.uses_worktree());
    assert!(!BotRole::Human.uses_worktree());

    assert_eq!(BotRole::Human.priority(), PRIORITY_HUMAN);
    assert_eq!(BotRole::Admin.priority(), PRIORITY_ADMIN);
    assert_eq!(BotRole::Planner.priority(), PRIORITY_WORKER);
    assert_eq!(BotRole::Worker.priority(), PRIORITY_WORKER);
    assert_eq!(BotRole::Reviewer.priority(), PRIORITY_WORKER);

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

    let task = BlackboardTask {
        id: "task-1".into(),
        project_id: "proj-1".into(),
        swarm_id: Some("swarm-1".into()),
        title: "Bootstrap core".into(),
        deps: vec![],
        assignee_bot_id: Some("bot-1".into()),
        reviewer_bot_id: Some("rev-1".into()),
        branch: Some("feat/core".into()),
        status: TaskStatus::ReadyForReview,
        pow_status: Some("verified".into()),
        pow_evidence_json: Some("{}".into()),
        review_rounds: 1,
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
            deps: vec![],
            assignee_bot_id: None,
            reviewer_bot_id: None,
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
        },
        ConfigPatch {
            locale: Some(Locale::Zh),
            ..Default::default()
        },
        PromptRecord {
            role: "worker".into(),
            content: "# Worker".into(),
            is_override: false,
            frontmatter: serde_json::json!({}),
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
