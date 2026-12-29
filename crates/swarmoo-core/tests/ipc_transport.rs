use std::path::PathBuf;
use std::time::Duration;

use swarmoo_core::{
    AssetLayer, BindingScope, BlackboardTask, BotRole, BotSpawnSpec, BotState, CapabilityAsset,
    CapabilityBinding, CapabilityKind, CapabilityPreviewResult, CapabilitySummary,
    CapabilityVersionRecord, ChatMessage, ConfigPatch, EnforcedRunPolicy, EngineKind,
    FindingAdjudication, ImportedSkillReport, InboxCategory, InboxNew, InboxScope, InboxStatus,
    IpcClient, IpcEvent, IpcFrame, IpcListener, IpcRequest, IpcResponse, JrpgTheme, Locale,
    MAX_IPC_FRAME_BYTES, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN, PowCommandResult, PowEvidence,
    ProjectSpec, PromptAsset, PromptFrontmatter, RatchetResult, ResolvedCapabilityBundle,
    ResolvedSkillEntry, ReviewFinding, ReviewSeverity, RiskLane, SafetyMode, ScopeLeaseRecord,
    SkillActivationMode, SkillAsset, SkillFrontmatter, SkillScriptTrust, TaskExecutionMode,
    TaskSpec, TaskStatus, VersionPin, WorkerRunRecord, WorkerRunRole, WorkerRunStatus, read_frame,
    write_frame,
};

#[test]
fn every_ipc_request_response_and_event_variant_round_trips_json() {
    let requests = vec![
        IpcRequest::Ping,
        IpcRequest::DaemonStop,
        IpcRequest::GetSnapshot,
        IpcRequest::ConfigGet,
        IpcRequest::ConfigUpdate(ConfigPatch {
            locale: Some(Locale::Zh),
            ..Default::default()
        }),
        IpcRequest::ProjectList,
        IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("p1".into()),
            name: "demo".into(),
            primary_repo_path: PathBuf::from("/repo"),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Classroom,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }),
        IpcRequest::BotList {
            project_id: Some("p1".into()),
        },
        IpcRequest::BotSpawn(BotSpawnSpec {
            id: None,
            project_id: "p1".into(),
            nickname: Some("Bob".into()),
            avatar_id: None,
            engine: EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: Some("t1".into()),
            branch: Some("feat/t1".into()),
        }),
        IpcRequest::BotTeardown {
            bot_id: "b1".into(),
        },
        IpcRequest::BotHookReport {
            bot_id: "b1".into(),
            state_hint: BotState::WaitingHuman,
        },
        IpcRequest::PtyAttach {
            bot_id: "b1".into(),
            cols: 120,
            rows: 40,
        },
        IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: vec![0x03],
        },
        IpcRequest::PtyResize {
            bot_id: "b1".into(),
            cols: 100,
            rows: 30,
        },
        IpcRequest::ChatPost {
            project_id: "p1".into(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "hi".into(),
        },
        IpcRequest::ChatList {
            project_id: "p1".into(),
            channel_id: "main".into(),
            limit: 50,
        },
        IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some("p1".into()),
            sender_bot_id: None,
            category: InboxCategory::Approval,
            payload_json: "{}".into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        }),
        IpcRequest::InboxList {
            scope: "user".into(),
            project_id: Some("p1".into()),
            bot_id: None,
            status: Some(InboxStatus::Pending),
            limit: Some(20),
        },
        IpcRequest::InboxResolve {
            item_id: "i1".into(),
            approved: true,
            note: Some("ok".into()),
        },
        IpcRequest::BbGet {
            namespace: "project:p1".into(),
            key: "k1".into(),
        },
        IpcRequest::BbCasSet {
            namespace: "project:p1".into(),
            key: "k1".into(),
            expected_version: 1,
            value_json: "{}".into(),
            updated_by: "b1".into(),
        },
        IpcRequest::BbSearch {
            project_id: "p1".into(),
            query: "foo:bar".into(),
            tier: Some("warm".into()),
            limit: 10,
        },
        IpcRequest::TaskList {
            project_id: Some("p1".into()),
            status: Some(TaskStatus::Pending),
            lane: Some(RiskLane::Standard),
            task_id: None,
            limit: Some(20),
        },
        IpcRequest::TaskUpsert(TaskSpec {
            id: None,
            project_id: "p1".into(),
            swarm_id: None,
            title: "t".into(),
            description: "desc".into(),
            deps: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("core".into()),
            write_allowlist: vec!["crates/**".into()],
            scenarios: vec!["feature-standard".into()],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            actor_id: None,
            branch: None,
            status: Some(TaskStatus::InProgress),
        }),
        IpcRequest::TaskSubmitPow {
            task_id: "t1".into(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "passed".into(),
                }],
                diff_stat: "1 file".into(),
                notes: None,
                ratchets: vec![],
            },
        },
        IpcRequest::TaskReviewSubmit {
            task_id: "t1".into(),
            reviewer_id: Some("run-rev".into()),
            winner_candidate: Some("a".into()),
            summary: "ok".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: Some("src/lib.rs".into()),
                line: Some(12),
                rationale: "bug".into(),
                adjudication: None,
                adjudication_note: None,
            }],
        },
        IpcRequest::TaskAdjudicateFinding {
            task_id: "t1".into(),
            round: 1,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("false positive".into()),
        },
        IpcRequest::TaskRunRatchets {
            task_id: "t1".into(),
        },
        IpcRequest::WorkerRunList {
            project_id: Some("p1".into()),
            task_id: Some("t1".into()),
            orchestration_run_id: None,
            status: Some(WorkerRunStatus::Running),
            limit: Some(10),
        },
        IpcRequest::WorkerRunGet {
            run_id: "run-1".into(),
        },
        IpcRequest::WorkerRunCancel {
            run_id: "run-1".into(),
        },
        IpcRequest::WorkerTerminalAttach {
            run_id: "run-1".into(),
            cols: 80,
            rows: 24,
        },
        IpcRequest::ScopeLeaseList {
            project_id: Some("p1".into()),
        },
        IpcRequest::ShimCheck {
            bot_id: "b1".into(),
            program: "git".into(),
            args: vec!["push".into()],
            cwd: PathBuf::from("/wt"),
        },
        IpcRequest::QuotaProbeNow,
        IpcRequest::SleepytokenTick {
            project_id: "p1".into(),
        },
        IpcRequest::CapabilityList {
            kind: Some(CapabilityKind::Skill),
            project_id: Some("p1".into()),
            query: Some("tdd".into()),
        },
        IpcRequest::CapabilityGet {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            project_id: Some("p1".into()),
            version: VersionPin::Latest,
        },
        IpcRequest::CapabilitySave {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            layer: AssetLayer::Global,
            project_id: None,
            content: "# worker".into(),
            note: Some("init".into()),
        },
        IpcRequest::CapabilityDeleteOverride {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            layer: AssetLayer::Project,
            project_id: Some("p1".into()),
        },
        IpcRequest::CapabilityVersions {
            kind: CapabilityKind::Skill,
            id: "tdd-seam".into(),
            layer: AssetLayer::Global,
            project_id: None,
        },
        IpcRequest::CapabilityRollback {
            kind: CapabilityKind::Skill,
            id: "tdd-seam".into(),
            layer: AssetLayer::Global,
            project_id: None,
            target_version: 1,
        },
        IpcRequest::SkillImportDir {
            src_dir: PathBuf::from("/tmp/ext-skill"),
            layer: AssetLayer::Global,
            project_id: None,
        },
        IpcRequest::ProjectBatchUpsert(vec![ProjectSpec {
            id: Some("p-batch".into()),
            name: "Batch".into(),
            primary_repo_path: PathBuf::from("/tmp/batch"),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }]),
        IpcRequest::InboxReopen {
            item_id: "inb-1".into(),
        },
        IpcRequest::TaskCancel {
            task_id: "t1".into(),
        },
        IpcRequest::TaskDelete {
            task_id: "t1".into(),
        },
        IpcRequest::SkillSetScriptTrust {
            skill_id: "ext-skill".into(),
            layer: AssetLayer::Global,
            project_id: None,
            trusted: true,
        },
        IpcRequest::SkillListForContext {
            project_id: Some("p1".into()),
            bot_id: None,
            run_id: Some("run-1".into()),
            bundle_hash: Some("hash".into()),
        },
        IpcRequest::SkillRead {
            skill_id: "tdd-seam".into(),
            subpath: Some("SKILL.md".into()),
            project_id: Some("p1".into()),
            caller_id: Some("run-1".into()),
            bundle_hash: Some("hash".into()),
        },
        IpcRequest::CapabilityBindingUpsert(CapabilityBinding {
            id: "bind-1".into(),
            project_id: "".into(),
            scope: BindingScope::Global,
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec!["feature-standard".into()],
            skill_ops: vec![],
            updated_at: 1,
        }),
        IpcRequest::CapabilityBindingDelete {
            binding_id: "bind-1".into(),
        },
        IpcRequest::CapabilityBindingList {
            project_id: Some("p1".into()),
        },
        IpcRequest::CapabilityPreview {
            project_id: "p1".into(),
            role: BotRole::Worker,
            bot_id: None,
            task_spec: None,
        },
        IpcRequest::TemplateExport {
            project_id: "p1".into(),
            dest: PathBuf::from("/tmp/tpl.zip"),
        },
        IpcRequest::TemplateImport {
            src: PathBuf::from("/tmp/tpl.zip"),
            repo_path: PathBuf::from("/repo"),
        },
        IpcRequest::RemoteToggle {
            enabled: true,
            password: Some("pw".into()),
        },
    ];
    for req in requests {
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<IpcRequest>(&json).unwrap(), req);
    }

    let sample_run = WorkerRunRecord {
        id: "run-1".into(),
        project_id: "p1".into(),
        task_id: "t1".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::ClaudeCode,
        model: Some("haiku".into()),
        effort: Some("low".into()),
        cli_session_id: Some("sid-1".into()),
        worktree_path: PathBuf::from("/wt"),
        branch: Some("feat/t1".into()),
        bundle_hash: "h1".into(),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 1,
        output_tokens: 2,
        fallback_warning: None,
        error_summary: None,
        started_at: 1,
        finished_at: None,
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    };
    let sample_task = BlackboardTask {
        id: "t1".into(),
        project_id: "p1".into(),
        swarm_id: None,
        title: "t".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::Pending,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    };
    let sample_skill = SkillAsset {
        id: "tdd-seam".into(),
        layer: AssetLayer::Builtin,
        version: 1,
        content_sha256: "sha".into(),
        frontmatter: SkillFrontmatter::default(),
        raw_markdown: "raw".into(),
        stripped_body: "body".into(),
        references: vec![],
        scripts: vec![],
        script_trust: SkillScriptTrust::Untrusted,
        hit_count: 0,
        last_used_at: None,
    };
    let sample_binding = CapabilityBinding {
        id: "bind-1".into(),
        project_id: "".into(),
        scope: BindingScope::Global,
        prompt_override: None,
        prompt_version: VersionPin::Latest,
        scenarios: vec![],
        skill_ops: vec![],
        updated_at: 1,
    };

    let responses = vec![
        IpcResponse::ack("ok"),
        IpcResponse::Projects(vec![]),
        IpcResponse::Bots(vec![]),
        IpcResponse::Tasks(vec![sample_task.clone()]),
        IpcResponse::RatchetResults(vec![RatchetResult {
            ratchet_id: "r1".into(),
            command: "true".into(),
            exit_code: 0,
            timed_out: false,
            duration_ms: 5,
            summary: "ok".into(),
            verified_by_daemon: true,
        }]),
        IpcResponse::WorkerRuns(vec![sample_run.clone()]),
        IpcResponse::WorkerRun(sample_run.clone()),
        IpcResponse::ScopeLeases(vec![ScopeLeaseRecord {
            lease_id: "l1".into(),
            project_id: "p1".into(),
            task_id: "t1".into(),
            holder_run_id: "run-1".into(),
            scope: "core".into(),
            write_allowlist: vec![],
            acquired_at: 1,
        }]),
        IpcResponse::Capabilities(vec![CapabilitySummary {
            kind: CapabilityKind::Skill,
            id: "tdd-seam".into(),
            layer: AssetLayer::Builtin,
            version: 1,
            display_name: "TDD".into(),
            description: "desc".into(),
            default_mode: Some(SkillActivationMode::OnDemand),
            default_lane: None,
            script_trust: Some(SkillScriptTrust::Untrusted),
            has_scripts: false,
            hit_count: 0,
            last_used_at: None,
        }]),
        IpcResponse::Capability(CapabilityAsset::Prompt(PromptAsset {
            id: "worker".into(),
            layer: AssetLayer::Builtin,
            version: 1,
            content_sha256: "sha".into(),
            frontmatter: PromptFrontmatter::default(),
            raw_markdown: "raw".into(),
            stripped_body: "body".into(),
        })),
        IpcResponse::CapabilityVersions(vec![CapabilityVersionRecord {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            layer: AssetLayer::Global,
            version: 1,
            content_sha256: "sha".into(),
            created_at: 1,
            note: None,
        }]),
        IpcResponse::SkillImported(ImportedSkillReport {
            asset: sample_skill.clone(),
            scripts_tree_sha256: Some("abc".into()),
            imported_ids: vec![sample_skill.id.clone()],
            batch: vec![sample_skill],
            batch_script_hashes: vec![("tdd-seam".into(), "abc".into())],
        }),
        IpcResponse::SkillsForContext(vec![ResolvedSkillEntry {
            id: "tdd-seam".into(),
            layer: AssetLayer::Builtin,
            version: 1,
            mode: SkillActivationMode::OnDemand,
            description: "desc".into(),
            stripped_body: "body".into(),
            root_dir: None,
        }]),
        IpcResponse::SkillFile {
            skill_id: "tdd-seam".into(),
            subpath: "SKILL.md".into(),
            content: "# TDD".into(),
        },
        IpcResponse::CapabilityBindings(vec![sample_binding.clone()]),
        IpcResponse::CapabilityBinding(sample_binding),
        IpcResponse::CapabilityPreview(CapabilityPreviewResult {
            bundle: ResolvedCapabilityBundle {
                bundle_hash: "h1".into(),
                prompt_id: "worker".into(),
                prompt_version: 1,
                prompt_layer: AssetLayer::Builtin,
                prompt_body: "body".into(),
                always_skills: vec![],
                on_demand_skills: vec![],
                effective_lane: RiskLane::Standard,
                ratchets: vec![],
                policy: EnforcedRunPolicy {
                    model_slot: ModelSlot::Coder,
                    read_only: false,
                    allowed_swarmoo_tools: vec!["skill_list".into(), "skill_read".into()],
                },
            },
            hot_context_md: "# ctx".into(),
            estimated_tokens: 10,
            budget_tokens: 2_500,
        }),
        IpcResponse::CasConflict {
            current_version: 7,
            current_value_json: r#"{"v":7}"#.into(),
        },
        IpcResponse::ShimVerdict {
            allow: false,
            extra_args: vec!["-c".into(), "core.fsmonitor=false".into()],
            reason: Some("needs approval".into()),
        },
        IpcResponse::Error {
            code: "not_found".into(),
            message: "missing".into(),
        },
    ];
    for resp in responses {
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(serde_json::from_str::<IpcResponse>(&json).unwrap(), resp);
    }

    let events = vec![
        IpcEvent::PtySnapshot {
            bot_id: "b1".into(),
            cols: 80,
            rows: 24,
            vt_replay: b"\x1b[32mhi\x1b[0m".to_vec(),
        },
        IpcEvent::PtyOutput {
            bot_id: "b1".into(),
            seq: 42,
            data: b"ok\r\n".to_vec(),
        },
        IpcEvent::BotStateChanged {
            bot_id: "b1".into(),
            state: BotState::Coding,
        },
        IpcEvent::InboxUpdated {
            item_id: "i1".into(),
            scope: "user".into(),
        },
        IpcEvent::ChatMessageAdded(ChatMessage {
            id: "m1".into(),
            project_id: "p1".into(),
            channel_id: "main".into(),
            sender_bot_id: "human".into(),
            priority: PRIORITY_HUMAN,
            content: "go".into(),
            created_at: 1,
        }),
        IpcEvent::TaskUpdated(sample_task),
        IpcEvent::WorkerRunUpdated(sample_run),
        IpcEvent::WorkerSnapshot {
            run_id: "run-1".into(),
            task_id: "t1".into(),
            cols: 80,
            rows: 24,
            vt_replay: b"hi".to_vec(),
        },
        IpcEvent::WorkerOutput {
            run_id: "run-1".into(),
            task_id: "t1".into(),
            seq: 1,
            data: b"ok\r\n".to_vec(),
        },
        IpcEvent::SchedulerNotice {
            project_id: "p1".into(),
            task_id: Some("t1".into()),
            code: "single_engine_fallback".into(),
            message: "warn".into(),
        },
        IpcEvent::WorkspaceChanged,
    ];
    for ev in events {
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<IpcEvent>(&json).unwrap(), ev);
        let frame = IpcFrame::Event(ev);
        let fjson = serde_json::to_string(&frame).unwrap();
        assert_eq!(serde_json::from_str::<IpcFrame>(&fjson).unwrap(), frame);
    }
}

#[tokio::test]
async fn unix_listener_sets_0600_mode_and_streams_length_prefixed_frames() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("daemon.sock");
    let listener = IpcListener::bind(&sock).await.unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket mode must be 0600, got {mode:o}");
    }

    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let req: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!(
            req,
            IpcFrame::Request {
                id: 1,
                req: IpcRequest::Ping,
                worker_token: None,
            }
        );
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id: 1,
                resp: IpcResponse::ack("pong"),
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut stream,
            &IpcFrame::Event(IpcEvent::BotStateChanged {
                bot_id: "b1".into(),
                state: BotState::Running,
            }),
        )
        .await
        .unwrap();
    });

    let mut session = swarmoo_core::IpcSession::connect(&sock).await.unwrap();
    let resp = session.request(IpcRequest::Ping).await.unwrap();
    assert_eq!(resp, IpcResponse::ack("pong"));
    let second = session.recv_event().await.unwrap();
    assert_eq!(
        second,
        IpcEvent::BotStateChanged {
            bot_id: "b1".into(),
            state: BotState::Running,
        }
    );
    assert!(session.recv_event().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn ipc_session_rejects_post_disconnect_requests_and_never_deadlocks_under_event_burst() {
    // 1. Post-EOF request must fail immediately instead of hanging forever.
    let dir = tempfile::tempdir().unwrap();
    let sock_eof = dir.path().join("eof.sock");
    let listener = IpcListener::bind(&sock_eof).await.unwrap();
    let server_eof = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        drop(stream);
    });
    let mut session = swarmoo_core::IpcSession::connect(&sock_eof).await.unwrap();
    server_eof.await.unwrap();
    // Wait until reader observes EOF.
    assert!(session.recv_event().await.is_none());
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        session.request(IpcRequest::Ping),
    )
    .await
    .expect("post-disconnect request must not hang")
    .expect_err("post-disconnect request must return error");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);

    // 2. Single-task consumer must not deadlock when >512 events arrive ahead of a Response.
    let sock_burst = dir.path().join("burst.sock");
    let listener = IpcListener::bind(&sock_burst).await.unwrap();
    let server_burst = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let req = read_frame::<_, IpcFrame>(&mut stream).await.unwrap().unwrap();
        let id = match req {
            IpcFrame::Request { id, .. } => id,
            other => panic!("unexpected frame: {other:?}"),
        };
        for seq in 0..600u64 {
            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::PtyOutput {
                    bot_id: "b1".into(),
                    seq,
                    data: b"x".to_vec(),
                }),
            )
            .await
            .unwrap();
        }
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id,
                resp: IpcResponse::ack("after-burst"),
            },
        )
        .await
        .unwrap();
    });
    let mut session = swarmoo_core::IpcSession::connect(&sock_burst).await.unwrap();
    let resp = tokio::time::timeout(
        Duration::from_secs(2),
        session.request(IpcRequest::Ping),
    )
    .await
    .expect("event burst must not deadlock response delivery")
    .unwrap();
    assert_eq!(resp, IpcResponse::ack("after-burst"));
    let mut received = 0;
    while let Some(ev) = session.recv_event().await {
        if matches!(ev, IpcEvent::PtyOutput { .. }) {
            received += 1;
        }
    }
    assert_eq!(received, 600);
    server_burst.await.unwrap();

    // 3. Dropping IpcSession/handle immediately closes the socket & aborts reader (no FD/task leak).
    let sock_drop = dir.path().join("drop.sock");
    let listener = IpcListener::bind(&sock_drop).await.unwrap();
    let server_drop = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let eof = tokio::time::timeout(
            Duration::from_secs(1),
            read_frame::<_, IpcFrame>(&mut stream),
        )
        .await
        .expect("server must observe EOF promptly when client drops IpcSessionHandle")
        .unwrap();
        assert!(eof.is_none());
    });
    let session = swarmoo_core::IpcSession::connect(&sock_drop).await.unwrap();
    let (handle, mut event_rx) = session.split();
    drop(handle);
    let ev = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .expect("event_rx must close promptly when handle drops");
    assert!(ev.is_none());
    server_drop.await.unwrap();
}

#[tokio::test]
async fn read_frame_rejects_oversized_and_truncated_payloads() {
    let oversized = ((MAX_IPC_FRAME_BYTES as u32) + 1).to_be_bytes();
    let mut cursor = std::io::Cursor::new(oversized.to_vec());
    let err = read_frame::<_, IpcRequest>(&mut cursor).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let mut truncated = std::io::Cursor::new(vec![0, 0, 0, 10, b'{', b'"']);
    let err = read_frame::<_, IpcRequest>(&mut truncated).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn test_spawned_ipc_target() {
    let Ok(sock) = std::env::var("SWARMOO_TEST_IPC_SERVER_SOCK") else {
        return;
    };
    let listener = IpcListener::bind(std::path::Path::new(&sock))
        .await
        .unwrap();
    let mut stream = listener.accept().await.unwrap();
    if let Some(IpcFrame::Request {
        id,
        req: IpcRequest::Ping,
        ..
    }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
    {
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id,
                resp: IpcResponse::ack("spawned"),
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn connect_or_spawn_launches_target_when_no_listener_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("auto.sock");
    let exe = std::env::current_exe().unwrap();
    let sock_str = sock.to_string_lossy().into_owned();

    let mut stream = IpcClient::connect_or_spawn_with(
        &sock,
        &exe,
        &["--exact", "test_spawned_ipc_target"],
        &[("SWARMOO_TEST_IPC_SERVER_SOCK", sock_str.as_str())],
        Duration::from_secs(5),
    )
    .await
    .unwrap();

    let resp = IpcClient::send_request(&mut stream, &IpcRequest::Ping)
        .await
        .unwrap();
    assert_eq!(resp, IpcResponse::ack("spawned"));
}
