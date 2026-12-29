use std::path::PathBuf;

use swarmoo_core::{
    AuditLayer, EngineKind, FindingAdjudication, InboxCategory, InboxNew, InboxScope,
    InboxStatus, IpcRequest, IpcResponse, JrpgTheme, MilestoneExecutionMode, MilestoneRecord,
    MilestoneStatus, OrchestrationConfig, OrchestrationRunStatus, OrchestrationStrategy,
    OrchestrationStrategyInput, PlanProposal, ProjectSpec, ProposedRatchet,
    ProposedRatchetStatus, RatchetSpec, SafetyMode, WorkerRunRecord, WorkerRunRole,
    WorkerRunStatus,
};
use swarmoo_daemon::harness::DaemonHarness;
use swarmoo_daemon::orchestrator::auth::{CallerPrincipal, WorkerTokenBinding};
use swarmoo_store::OrchestrationRunRecord;
use tempfile::tempdir;

async fn setup_project(h: &DaemonHarness) -> (String, PathBuf) {
    let dir = tempdir().unwrap();
    let repo = dir.keep();
    let resp = h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-1".into()),
            name: "demo".into(),
            primary_repo_path: repo.clone(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await;
    match resp {
        IpcResponse::Project(p) => (p.id, repo),
        other => panic!("expected Project, got {other:?}"),
    }
}

#[tokio::test]
async fn worker_token_registry_enforces_principal_auth_and_human_only_gates() {
    let home = tempdir().unwrap();
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let (project_id, _repo) = setup_project(&h).await;

    // 1. Human principal (None token) resolves cleanly.
    assert_eq!(
        h.core().worker_tokens().resolve(None).unwrap(),
        CallerPrincipal::Human
    );

    // 2. Invalid / empty / spoofed tokens fail closed with untrusted_audit_origin.
    for bad in ["", "   ", "deadbeef"] {
        let resp = h
            .core()
            .handle_request_with_token(IpcRequest::Ping, Some(bad))
            .await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"),
            "expected untrusted_audit_origin for {bad:?}, got {resp:?}"
        );
    }

    // 3. Mint a 256-bit (64 lowercase hex) RAM-only token for a SpecAuditor worker.
    let binding = WorkerTokenBinding {
        worker_run_id: "wrun-auditor-1".into(),
        role: WorkerRunRole::SpecAuditor,
        read_only: true,
        run_id: Some("orch-1".into()),
        milestone_scope: Some("ms-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::SpecConformance),
        clean_profile_dir: Some(home.path().join("profiles/wrun-auditor-1")),
    };
    let token = h.core().worker_tokens().issue(binding.clone());
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(
        h.core().worker_tokens().resolve(Some(&token)).unwrap(),
        CallerPrincipal::Worker(binding)
    );

    // 4. Worker calls to every human-only orchestration action return forbidden_worker_action.
    let human_only_reqs = vec![
        IpcRequest::OrchestrationStart(swarmoo_core::OrchestrationStartSpec {
            project_id: project_id.clone(),
            strategy: OrchestrationStrategyInput::Boost,
            objective: "test".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }),
        IpcRequest::OrchestrationPause {
            run_id: "orch-1".into(),
            reason: None,
        },
        IpcRequest::OrchestrationResume {
            run_id: "orch-1".into(),
            steering_note: None,
            add_constraints: vec![],
            budget_top_up: None,
            retry_milestone_id: None,
        },
        IpcRequest::OrchestrationCancel {
            run_id: "orch-1".into(),
        },
        IpcRequest::OrchestrationRotate {
            run_id: "orch-1".into(),
            reason: None,
        },
        IpcRequest::OrchestrationApprovePlan {
            run_id: "orch-1".into(),
            approved: true,
            note: None,
        },
        IpcRequest::OrchestrationApproveRatchet {
            run_id: "orch-1".into(),
            proposed_ratchet_id: "prat-1".into(),
            approved: true,
            note: None,
        },
        IpcRequest::OrchestrationAdjudicateFinding {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::SpecConformance,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: None,
        },
        IpcRequest::OrchestrationProposePlan {
            run_id: "orch-1".into(),
            proposal: PlanProposal::default(),
        },
    ];
    for req in human_only_reqs {
        let resp = h
            .core()
            .handle_request_with_token(req, Some(&token))
            .await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
            "expected forbidden_worker_action, got {resp:?}"
        );
    }

    // 5. Worker cannot resolve InboxScope::User items.
    let user_item = match h
        .request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            project_id: Some(project_id.clone()),
            sender_bot_id: Some("bot-1".into()),
            target_bot_id: None,
            category: InboxCategory::Approval,
            priority: 10,
            payload_json: r#"{"kind":"test"}"#.into(),
            pow_evidence_json: None,
        }))
        .await
    {
        IpcResponse::InboxItem(it) => it,
        other => panic!("expected InboxItem, got {other:?}"),
    };
    let denied = h
        .core()
        .handle_request_with_token(
            IpcRequest::InboxResolve {
                item_id: user_item.id.clone(),
                approved: true,
                note: None,
            },
            Some(&token),
        )
        .await;
    assert!(
        matches!(denied, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
        "expected forbidden_worker_action for user inbox resolve, got {denied:?}"
    );
    assert_eq!(
        h.core().store().get_inbox_item(&user_item.id).unwrap().unwrap().status,
        InboxStatus::Pending
    );

    // 6. Audit submission rejects Human callers and Layer 1 DeterministicRatchet unconditionally.
    let human_audit = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: "orch-1".into(),
                milestone_scope: "ms-1".into(),
                layer: AuditLayer::SpecConformance,
                approved: true,
                summary: "spoof".into(),
                findings: vec![],
                winner_candidate: None,
            },
            None,
        )
        .await;
    assert!(
        matches!(human_audit, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"),
        "expected untrusted_audit_origin for human audit submit, got {human_audit:?}"
    );

    let l1_audit = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: "orch-1".into(),
                milestone_scope: "ms-1".into(),
                layer: AuditLayer::DeterministicRatchet,
                approved: true,
                summary: "spoof".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&token),
        )
        .await;
    assert!(
        matches!(l1_audit, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"),
        "expected untrusted_audit_origin for L1 audit submit, got {l1_audit:?}"
    );

    // 7. Revoked token is immediately rejected.
    assert!(h.core().worker_tokens().revoke_for_run("wrun-auditor-1") == 1);
    let after_revoke = h
        .core()
        .handle_request_with_token(IpcRequest::Ping, Some(&token))
        .await;
    assert!(
        matches!(after_revoke, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"),
        "expected untrusted_audit_origin after revoke, got {after_revoke:?}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn worker_run_list_filters_by_orchestration_run_id_and_inbox_resolve_uses_atomic_savepoints() {
    let home = tempdir().unwrap();
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let (project_id, repo) = setup_project(&h).await;

    // Seed two worker runs with different orchestration_run_ids.
    for (id, orch) in [("w-1", Some("orch-a")), ("w-2", Some("orch-b")), ("w-3", None)] {
        h.core()
            .store()
            .upsert_worker_run(WorkerRunRecord {
                id: id.into(),
                project_id: project_id.clone(),
                task_id: "task-x".into(),
                parent_run_id: None,
                attempt: 1,
                role: WorkerRunRole::Implementer,
                engine: EngineKind::ClaudeCode,
                model: None,
                effort: None,
                cli_session_id: None,
                worktree_path: repo.clone(),
                branch: None,
                bundle_hash: "0".repeat(64),
                read_only: false,
                status: WorkerRunStatus::Succeeded,
                exit_code: Some(0),
                input_tokens: 0,
                output_tokens: 0,
                fallback_warning: None,
                error_summary: None,
                started_at: 100,
                finished_at: Some(101),
                orchestration_run_id: orch.map(str::to_string),
                milestone_id: None,
                generation: None,
            })
            .await
            .unwrap();
    }

    match h
        .request(IpcRequest::WorkerRunList {
            project_id: Some(project_id.clone()),
            task_id: None,
            orchestration_run_id: Some("orch-a".into()),
            status: None,
            limit: None,
        })
        .await
    {
        IpcResponse::WorkerRuns(runs) => {
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].id, "w-1");
        }
        other => panic!("expected WorkerRuns, got {other:?}"),
    }

    // Seed an orchestration run awaiting plan approval + pending proposed ratchet + inbox cards.
    let now = h.core().now_utc_ts();
    h.core()
        .store()
        .upsert_orchestration_run(OrchestrationRunRecord {
            id: "orch-plan".into(),
            project_id: project_id.clone(),
            strategy: OrchestrationStrategy::Teamwork,
            entry_alias: None,
            objective: "ship feature".into(),
            constraints: vec![],
            status: OrchestrationRunStatus::AwaitingPlanApproval,
            paused_from_status: None,
            paused_cursor_json: None,
            pause_reason: None,
            stop_reason: None,
            audit_config_version: 1,
            config: OrchestrationConfig::default(),
            branch: None,
            base_commit_sha: None,
            best_verified_commit_sha: None,
            landing_status: None,
            current_round: 0,
            current_generation: 1,
            consecutive_plateau_rounds: 0,
            last_diff_digest: None,
            total_input_tokens: 0,
            total_output_tokens: 0,
            created_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();
    h.core()
        .store()
        .upsert_orchestration_milestone(MilestoneRecord {
            run_id: "orch-plan".into(),
            id: "ms-1".into(),
            seq_order: 1,
            title: "m1".into(),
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
            status: MilestoneStatus::Pending,
            audit_attempts: 0,
            audit_base_commit_sha: None,
            checkpoint_commit_sha: None,
            worktree_path: None,
            updated_at: now,
        })
        .await
        .unwrap();

    let plan_inbox = match h
        .request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            project_id: Some(project_id.clone()),
            sender_bot_id: Some("daemon".into()),
            target_bot_id: None,
            category: InboxCategory::Approval,
            priority: 10,
            payload_json: serde_json::json!({
                "kind": "orchestration_plan_approval",
                "run_id": "orch-plan",
            })
            .to_string(),
            pow_evidence_json: None,
        }))
        .await
    {
        IpcResponse::InboxItem(it) => it,
        other => panic!("expected InboxItem, got {other:?}"),
    };

    let ratchet_inbox = match h
        .request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            project_id: Some(project_id.clone()),
            sender_bot_id: Some("daemon".into()),
            target_bot_id: None,
            category: InboxCategory::Approval,
            priority: 10,
            payload_json: serde_json::json!({
                "kind": "proposed_ratchet_approval",
                "run_id": "orch-plan",
                "proposed_ratchet_id": "prat-1",
            })
            .to_string(),
            pow_evidence_json: None,
        }))
        .await
    {
        IpcResponse::InboxItem(it) => it,
        other => panic!("expected InboxItem, got {other:?}"),
    };

    h.core()
        .store()
        .upsert_proposed_ratchet(ProposedRatchet {
            id: "prat-1".into(),
            run_id: "orch-plan".into(),
            milestone_id: Some("ms-1".into()),
            proposed_by_run_id: "w-1".into(),
            ratchet: RatchetSpec {
                id: "r-new".into(),
                command: "echo".into(),
                args: vec!["ok".into()],
                timeout_secs: 10,
                working_subdir: None,
            },
            rationale: "verify build".into(),
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: Some(ratchet_inbox.id.clone()),
            resolved_by: None,
            resolved_at: None,
            created_at: now,
        })
        .await
        .unwrap();

    // Resolving plan approval inbox while a ProposedRatchet is still PendingApproval atomically
    // bumps audit_config_version and pauses with PendingRatchetApproval until the ratchet resolves.
    let resp = h
        .request(IpcRequest::InboxResolve {
            item_id: plan_inbox.id.clone(),
            approved: true,
            note: Some("looks good".into()),
        })
        .await;
    assert!(matches!(resp, IpcResponse::InboxItem(it) if it.status == InboxStatus::Approved));
    let run = h
        .core()
        .store()
        .get_orchestration_run("orch-plan")
        .unwrap()
        .unwrap();
    assert_eq!(run.status, OrchestrationRunStatus::Paused);
    assert_eq!(
        run.pause_reason,
        Some(swarmoo_core::PauseReason::PendingRatchetApproval)
    );
    assert_eq!(run.audit_config_version, 2);

    // Resolving proposed ratchet inbox atomically approves ratchet, bumps audit_config_version,
    // and unpauses the run back to Running!
    let resp = h
        .request(IpcRequest::InboxResolve {
            item_id: ratchet_inbox.id.clone(),
            approved: true,
            note: Some("safe".into()),
        })
        .await;
    assert!(matches!(resp, IpcResponse::InboxItem(it) if it.status == InboxStatus::Approved));
    let prat = h
        .core()
        .store()
        .get_proposed_ratchet("prat-1")
        .unwrap()
        .unwrap();
    assert_eq!(prat.status, ProposedRatchetStatus::Approved);
    assert_eq!(prat.resolved_by.as_deref(), Some("human"));
    let run = h
        .core()
        .store()
        .get_orchestration_run("orch-plan")
        .unwrap()
        .unwrap();
    assert_eq!(run.status, OrchestrationRunStatus::Running);
    assert_eq!(run.audit_config_version, 3);

    h.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn native_worker_backend_redacts_secrets_before_jsonl_and_events() {
    use swarmoo_cli_adapter::WorkerLaunchPlan;
    use swarmoo_daemon::worker_runner::{NativeWorkerBackend, WorkerBackend};

    let dir = tempdir().unwrap();
    let logs_dir = dir.path().join("logs");
    let backend = NativeWorkerBackend::new(&logs_dir);

    let secret_sk = "sk-proj-1234567890abcdefghijklmnop";
    let secret_bearer = "supersecrettoken1234567890abcdef";
    let script = format!(
        "printf '%s\\n' 'hello token={secret_sk}'; printf '%s\\n' 'Authorization: Bearer {secret_bearer}' >&2"
    );
    let plan = WorkerLaunchPlan {
        program: "sh".into(),
        args: vec!["-c".into(), script],
        env: vec![],
        cwd: dir.path().to_path_buf(),
        profile_dir: dir.path().to_path_buf(),
        mcp_config_path: None,
    };

    let mut handle = backend
        .spawn("run-redact", EngineKind::ClaudeCode, plan)
        .await
        .unwrap();
    let mut seen_events = Vec::new();
    while let Some(ev) = handle.next_event().await {
        seen_events.push(format!("{ev:?}"));
    }
    let _ = handle.exit_status().await.unwrap();

    let jsonl = std::fs::read_to_string(logs_dir.join("run-redact.jsonl")).unwrap();
    assert!(!jsonl.contains(secret_sk), "raw sk leaked to jsonl: {jsonl}");
    assert!(
        !jsonl.contains(secret_bearer),
        "raw bearer leaked to jsonl: {jsonl}"
    );
    assert!(jsonl.contains("[redacted]"), "expected [redacted] in jsonl: {jsonl}");

    let joined_events = seen_events.join("\n");
    assert!(
        !joined_events.contains(secret_sk),
        "raw sk leaked to events: {joined_events}"
    );
    assert!(
        !joined_events.contains(secret_bearer),
        "raw bearer leaked to events: {joined_events}"
    );
}

#[tokio::test]
async fn spawn_worker_run_persists_session_id_immediately_redacts_error_and_scopes_token() {
    use parking_lot::Mutex;
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent};
    use swarmoo_core::{RiskLane, TaskExecutionMode, TaskSpec};
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_daemon::worker_runner::{WorkerBackend, WorkerExitStatus, WorkerFuture, WorkerHandle};
    use swarmoo_quota::OsProbeEnv;
    use swarmoo_tunnel::DefaultTunnelBackend;
    use tokio::sync::{Notify, watch};

    struct GatedHandle {
        sent_session: bool,
        sent_error: bool,
        gate: Arc<Notify>,
        cancelled: Arc<AtomicBool>,
    }

    impl WorkerHandle for GatedHandle {
        fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
            Box::pin(async move {
                if !self.sent_session {
                    self.sent_session = true;
                    return Some(WorkerStreamEvent::SessionStarted {
                        cli_session_id: "sess-live-1".into(),
                    });
                }
                if !self.sent_error {
                    self.gate.notified().await;
                    self.sent_error = true;
                    return Some(WorkerStreamEvent::TurnCompleted {
                        is_error: true,
                        summary: "failed with api_key=sk-1234567890abcdefghij".into(),
                    });
                }
                None
            })
        }

        fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
            self.cancelled.store(true, Ordering::Release);
            self.gate.notify_waiters();
            Box::pin(async { Ok(()) })
        }

        fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
            let cancelled = self.cancelled.load(Ordering::Acquire);
            Box::pin(async move {
                Ok(WorkerExitStatus {
                    exit_code: Some(1),
                    cancelled,
                })
            })
        }
    }

    #[derive(Clone)]
    struct GatedBackend {
        gate: Arc<Notify>,
        captured_env: Arc<Mutex<Vec<(String, String)>>>,
        captured_run_id: Arc<Mutex<Option<String>>>,
    }

    impl WorkerBackend for GatedBackend {
        fn spawn(
            &self,
            run_id: &str,
            _engine: EngineKind,
            plan: WorkerLaunchPlan,
        ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
            *self.captured_env.lock() = plan.env.clone();
            *self.captured_run_id.lock() = Some(run_id.to_string());
            let gate = Arc::clone(&self.gate);
            Box::pin(async move {
                Ok(Box::new(GatedHandle {
                    sent_session: false,
                    sent_error: false,
                    gate,
                    cancelled: Arc::new(AtomicBool::new(false)),
                }) as Box<dyn WorkerHandle>)
            })
        }
    }

    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let gate = Arc::new(Notify::new());
    let backend = GatedBackend {
        gate: Arc::clone(&gate),
        captured_env: Arc::new(Mutex::new(vec![])),
        captured_run_id: Arc::new(Mutex::new(None)),
    };
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.path().to_path_buf()),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(backend.clone()),
            ratchet_runner: Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(StaticCliProbe::new([EngineKind::ClaudeCode])),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();

    let project_id = match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-sess".into()),
            name: "sess".into(),
            primary_repo_path: repo_dir.path().to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("expected Project, got {other:?}"),
    };

    let _task = core
        .handle_request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("task-sess".into()),
            project_id,
            swarm_id: None,
            title: "persist session".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("human".into()),
        }))
        .await;

    core.dispatch_scheduler(core.now_utc_ts()).await;

    // Wait while worker is still Running and blocked on gate: cli_session_id MUST already be in SQLite!
    let mut persisted_while_running = false;
    let mut run_id = String::new();
    for _ in 0..40 {
        if let Some(id) = backend.captured_run_id.lock().clone() {
            run_id = id;
            if let Ok(Some(rec)) = core.store().get_worker_run(&run_id)
                && rec.status == WorkerRunStatus::Running
                && rec.cli_session_id.as_deref() == Some("sess-live-1")
            {
                persisted_while_running = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        persisted_while_running,
        "cli_session_id must be persisted immediately on SessionStarted while Running"
    );

    // Worker token must be minted in env and valid while worker runs.
    let token = backend
        .captured_env
        .lock()
        .iter()
        .find(|(k, _)| k == "SWARMOO_WORKER_TOKEN")
        .map(|(_, v)| v.clone())
        .expect("SWARMOO_WORKER_TOKEN must be injected into spawned worker env");
    assert!(core.worker_tokens().resolve(Some(&token)).is_ok());

    // Release gate so worker finishes with secret error_summary.
    gate.notify_waiters();
    let mut finished = None;
    for _ in 0..40 {
        if let Ok(Some(rec)) = core.store().get_worker_run(&run_id)
            && rec.status != WorkerRunStatus::Running
        {
            finished = Some(rec);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let finished = finished.expect("worker run should finish");
    let err = finished.error_summary.unwrap_or_default();
    assert!(
        !err.contains("sk-1234567890abcdefghij"),
        "secret leaked into error_summary: {err}"
    );
    assert!(err.contains("[redacted]"), "expected [redacted] in error_summary: {err}");
    assert!(
        core.worker_tokens().resolve(Some(&token)).is_err(),
        "worker token must be revoked after run finishes"
    );

    core.shutdown().await;
}

#[tokio::test]
async fn silent_worker_is_preempted_immediately_by_cancel_and_awaits_exit_confirmation() {
    use parking_lot::Mutex;
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent};
    use swarmoo_core::{RiskLane, TaskExecutionMode, TaskSpec};
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_daemon::worker_runner::{
        WorkerBackend, WorkerExitStatus, WorkerFuture, WorkerHandle,
    };
    use swarmoo_quota::OsProbeEnv;
    use swarmoo_tunnel::DefaultTunnelBackend;
    use tokio::sync::watch;

    struct SilentHandle {
        cancel_called: Arc<AtomicBool>,
        exit_confirmed: Arc<AtomicBool>,
    }

    impl WorkerHandle for SilentHandle {
        fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
            Box::pin(std::future::pending())
        }

        fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
            let cancel_called = Arc::clone(&self.cancel_called);
            let exit_confirmed = Arc::clone(&self.exit_confirmed);
            Box::pin(async move {
                cancel_called.store(true, Ordering::Release);
                tokio::time::sleep(Duration::from_millis(40)).await;
                exit_confirmed.store(true, Ordering::Release);
                Ok(())
            })
        }

        fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
            let cancelled = self.cancel_called.load(Ordering::Acquire);
            let confirmed = self.exit_confirmed.load(Ordering::Acquire);
            Box::pin(async move {
                assert!(confirmed, "exit_status must not complete before cancel reaps child");
                Ok(WorkerExitStatus {
                    exit_code: Some(137),
                    cancelled,
                })
            })
        }
    }

    #[derive(Clone)]
    struct SilentBackend {
        cancel_called: Arc<AtomicBool>,
        exit_confirmed: Arc<AtomicBool>,
        captured_run_id: Arc<Mutex<Option<String>>>,
    }

    impl WorkerBackend for SilentBackend {
        fn spawn(
            &self,
            run_id: &str,
            _engine: EngineKind,
            _plan: WorkerLaunchPlan,
        ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
            *self.captured_run_id.lock() = Some(run_id.to_string());
            let cancel_called = Arc::clone(&self.cancel_called);
            let exit_confirmed = Arc::clone(&self.exit_confirmed);
            Box::pin(async move {
                Ok(Box::new(SilentHandle {
                    cancel_called,
                    exit_confirmed,
                }) as Box<dyn WorkerHandle>)
            })
        }
    }

    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let cancel_called = Arc::new(AtomicBool::new(false));
    let exit_confirmed = Arc::new(AtomicBool::new(false));
    let backend = SilentBackend {
        cancel_called: Arc::clone(&cancel_called),
        exit_confirmed: Arc::clone(&exit_confirmed),
        captured_run_id: Arc::new(Mutex::new(None)),
    };
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.path().to_path_buf()),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(backend.clone()),
            ratchet_runner: Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(StaticCliProbe::new([EngineKind::ClaudeCode])),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();

    let project_id = match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-silent".into()),
            name: "silent".into(),
            primary_repo_path: repo_dir.path().to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("expected Project, got {other:?}"),
    };

    let _ = core
        .handle_request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("task-silent".into()),
            project_id,
            swarm_id: None,
            title: "silent worker".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("human".into()),
        }))
        .await;

    core.dispatch_scheduler(core.now_utc_ts()).await;

    let mut run_id = None;
    for _ in 0..40 {
        if let Some(id) = backend.captured_run_id.lock().clone() {
            run_id = Some(id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let run_id = run_id.expect("silent worker should spawn");

    let started = Instant::now();
    assert!(core.scheduler().request_cancel(&run_id));

    let mut cancelled_rec = None;
    for _ in 0..50 {
        if let Ok(Some(rec)) = core.store().get_worker_run(&run_id)
            && rec.status == WorkerRunStatus::Cancelled
        {
            cancelled_rec = Some(rec);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        cancelled_rec.is_some(),
        "silent worker must be preempted immediately without waiting for next_event()"
    );
    assert!(cancel_called.load(Ordering::Acquire));
    assert!(exit_confirmed.load(Ordering::Acquire));
    assert!(started.elapsed() < Duration::from_millis(900));

    core.shutdown().await;
}

#[tokio::test]
async fn consume_worker_stream_preempts_silent_worker_on_timeout() {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use swarmoo_cli_adapter::WorkerStreamEvent;
    use swarmoo_daemon::worker_runner::{
        WorkerExitStatus, WorkerFuture, WorkerHandle, consume_worker_stream,
    };
    use tokio::sync::watch;

    struct HungHandle {
        cancelled: Arc<AtomicBool>,
    }

    impl WorkerHandle for HungHandle {
        fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
            Box::pin(std::future::pending())
        }
        fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
            self.cancelled.store(true, Ordering::Release);
            Box::pin(async { Ok(()) })
        }
        fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
            let cancelled = self.cancelled.load(Ordering::Acquire);
            Box::pin(async move {
                Ok(WorkerExitStatus {
                    exit_code: Some(124),
                    cancelled,
                })
            })
        }
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    let mut handle = HungHandle {
        cancelled: Arc::clone(&cancelled),
    };
    let (_tx, rx) = watch::channel(false);
    let started = Instant::now();
    let out = consume_worker_stream(&mut handle, rx, Some(Duration::from_millis(60)), |_| async {})
        .await;
    assert!(out.timed_out);
    assert!(out.exit_status.cancelled);
    assert!(cancelled.load(Ordering::Acquire));
    assert!(started.elapsed() < Duration::from_millis(600));
}

#[tokio::test]
async fn legacy_scheduler_ignores_orchestration_tasks_and_rejects_direct_mutations() {
    use swarmoo_core::{
        BlackboardTask, PowEvidence, RiskLane, TaskExecutionMode, TaskSpec, TaskStatus,
    };

    let home = tempdir().unwrap();
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let (project_id, _repo) = setup_project(&h).await;

    // Seed an orchestration-owned Pending task directly in SQLite.
    h.core()
        .store()
        .upsert_task(BlackboardTask {
            id: "orch-task-1".into(),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "owned by orchestration".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: "repo".into(),
            write_allowlist: vec!["src/**".into()],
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
            orchestration_run_id: Some("orch-99".into()),
            milestone_id: Some("ms-1".into()),
            local_task_id: Some("t1".into()),
            criteria: vec![],
        })
        .await
        .unwrap();

    // Legacy dispatch_ready must NEVER spawn a worker for an orchestration-owned task.
    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    assert!(
        h.workers().spawned_calls().is_empty(),
        "legacy scheduler must ignore tasks with orchestration_run_id IS NOT NULL"
    );

    // Every legacy task mutation endpoint must fail with managed_by_orchestration.
    let mut_reqs = vec![
        IpcRequest::TaskUpsert(TaskSpec {
            id: Some("orch-task-1".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "overwrite".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("human".into()),
        }),
        IpcRequest::TaskCancel {
            task_id: "orch-task-1".into(),
        },
        IpcRequest::TaskDelete {
            task_id: "orch-task-1".into(),
        },
        IpcRequest::TaskSubmitPow {
            task_id: "orch-task-1".into(),
            pow: PowEvidence {
                commands: vec![],
                diff_stat: String::new(),
                notes: None,
                ratchets: vec![],
            },
        },
        IpcRequest::TaskReviewSubmit {
            task_id: "orch-task-1".into(),
            reviewer_id: None,
            winner_candidate: None,
            summary: "nope".into(),
            findings: vec![],
        },
        IpcRequest::TaskAdjudicateFinding {
            task_id: "orch-task-1".into(),
            round: 1,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: None,
        },
        IpcRequest::TaskRunRatchets {
            task_id: "orch-task-1".into(),
        },
    ];
    for req in mut_reqs {
        let resp = h.request(req).await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "managed_by_orchestration"),
            "expected managed_by_orchestration, got {resp:?}"
        );
    }

    h.shutdown().await;
}

#[tokio::test]
async fn server_loop_forwards_worker_token_envelope_and_uses_virtual_clock() {
    use chrono::{TimeZone, Utc};
    use std::sync::Arc;
    use std::time::Duration;
    use swarmoo_core::IpcClient;
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_daemon::server::run_server_loop;
    use swarmoo_daemon::worker_runner::ScriptedWorkerBackend;
    use swarmoo_quota::{FixtureProbeEnv, QuotaRoots};
    use swarmoo_tunnel::DefaultTunnelBackend;
    use tokio::sync::watch;

    let home = tempdir().unwrap();
    let paths = swarmoo_core::SwarmooPaths::from_home(home.path().to_path_buf());
    let fixed_now = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        paths.clone(),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(ScriptedWorkerBackend::new()),
            ratchet_runner: Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(StaticCliProbe::new([EngineKind::ClaudeCode])),
            probe_env: Arc::new(FixtureProbeEnv::new(
                fixed_now,
                QuotaRoots {
                    codex_homes: vec![],
                    claude_config_dirs: vec![],
                    agy_bin: None,
                },
            )),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx.clone(),
    )
    .await
    .unwrap();
    assert_eq!(core.now_utc_ts(), fixed_now.timestamp());

    let core_srv = Arc::clone(&core);
    let srv_task = tokio::spawn(async move {
        let _ = run_server_loop(core_srv, shutdown_rx).await;
    });
    for _ in 0..40 {
        if paths.ipc_socket().exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let token = core.worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-srv-1".into(),
        role: WorkerRunRole::Implementer,
        read_only: false,
        run_id: Some("orch-srv".into()),
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: None,
    });
    let denied = IpcClient::request_with_token(
        &paths.ipc_socket(),
        &IpcRequest::OrchestrationPause {
            run_id: "orch-srv".into(),
            reason: None,
        },
        Some(&token),
    )
    .await
    .unwrap();
    assert!(
        matches!(denied, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
        "server_loop must forward worker_token envelope, got {denied:?}"
    );

    let _ = shutdown_tx.send(true);
    let _ = srv_task.await;
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_test_repo(dir: &std::path::Path) -> String {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::create_dir_all(dir.join("protected")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
    std::fs::write(dir.join("protected/lock.toml"), "v = 1\n").unwrap();
    std::fs::write(
        dir.join("tests/basic.rs"),
        "#[test]\nfn adds_two_numbers() {\n    assert_eq!(2 + 2, 4);\n}\n",
    )
    .unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "base"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn empty_bundle() -> swarmoo_core::ResolvedCapabilityBundle {
    swarmoo_core::ResolvedCapabilityBundle {
        bundle_hash: "0".repeat(64),
        prompt_id: "worker".into(),
        prompt_version: 1,
        prompt_layer: swarmoo_core::AssetLayer::Builtin,
        prompt_body: "body".into(),
        always_skills: vec![],
        on_demand_skills: vec![],
        effective_lane: swarmoo_core::RiskLane::Standard,
        ratchets: vec![],
        policy: swarmoo_core::EnforcedRunPolicy {
            model_slot: swarmoo_core::ModelSlot::Coder,
            read_only: false,
            allowed_swarmoo_tools: vec![],
        },
    }
}

#[tokio::test]
async fn layer1_per_unit_baseline_rename_both_ends_protected_paths_and_symlink_escape() {
    use std::sync::Arc;
    use swarmoo_daemon::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
    use swarmoo_daemon::ratchet::{RatchetExecutor, ScriptedRatchetRunner, SkillScriptTrustMap};

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _main_base = init_test_repo(repo.path());

    // Simulate Milestone 1 commit committed on the branch before Milestone 2 starts.
    std::fs::write(repo.path().join("src/ms1.rs"), "pub fn ms1() {}\n").unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-m", "ms1"]);
    let ms2_base = git(repo.path(), &["rev-parse", "HEAD"]);

    // Milestone 2 only modifies src/ms2.rs (NOT src/ms1.rs).
    std::fs::write(repo.path().join("src/ms2.rs"), "pub fn ms2() {}\n").unwrap();

    let executor = RatchetExecutor::new(Arc::new(ScriptedRatchetRunner::new()), home.path().to_path_buf());
    let trust = SkillScriptTrustMap::new();
    let bundle = empty_bundle();

    // Per-unit baseline ms2_base allows write_allowlist = ["src/ms2.rs"] without flagging ms1.rs!
    let ok = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&ms2_base),
            write_allowlist: &["src/ms2.rs".into()],
            protected_paths: &["protected/**".into()],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(ok.passed, "expected ms2_base scoped pass, got {ok:?}");
    assert_eq!(ok.changed_paths, vec!["src/ms2.rs".to_string()]);

    // Rename out of protected path must catch OLD path as protected violation!
    git(repo.path(), &["mv", "protected/lock.toml", "src/moved.toml"]);
    let rename_fail = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&ms2_base),
            write_allowlist: &["**".into()],
            protected_paths: &["protected/**".into()],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(!rename_fail.passed, "rename moving protected file must fail L1");
    assert!(
        rename_fail
            .protected_path_violations
            .iter()
            .any(|p| p == "protected/lock.toml"),
        "expected protected/lock.toml in violations, got {rename_fail:?}"
    );
    git(repo.path(), &["mv", "src/moved.toml", "protected/lock.toml"]);

    // Canonical symlink escape in changed untracked file fails Layer 1 immediately.
    #[cfg(unix)]
    {
        let outside = tempdir().unwrap();
        let secret = outside.path().join("outside.txt");
        std::fs::write(&secret, "secret").unwrap();
        std::os::unix::fs::symlink(&secret, repo.path().join("src/escape_link")).unwrap();
        let sym_fail = execute_layer1_audit(
            &executor,
            &Layer1AuditReq {
                bundle: &bundle,
                extra_ratchets: &[],
                worktree_path: repo.path(),
                primary_repo: repo.path(),
                audit_base_commit_sha: Some(&ms2_base),
                write_allowlist: &["**".into()],
                protected_paths: &[],
                allow_test_modification: false,
                pre_snapshot: None,
                trust_map: &trust,
                criteria: &[],
                store: None,
                project_id: None,
            },
        )
        .await;
        assert!(!sym_fail.passed, "escaping symlink must fail L1");
        assert!(!sym_fail.symlink_violations.is_empty(), "expected symlink violation: {sym_fail:?}");
    }
}

#[tokio::test]
async fn layer1_test_anti_tamper_blocks_deletions_skip_markers_and_flags_when_opted_out() {
    use std::sync::Arc;
    use swarmoo_daemon::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
    use swarmoo_daemon::ratchet::{RatchetExecutor, ScriptedRatchetRunner, SkillScriptTrustMap};

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let base = init_test_repo(repo.path());
    let executor = RatchetExecutor::new(Arc::new(ScriptedRatchetRunner::new()), home.path().to_path_buf());
    let trust = SkillScriptTrustMap::new();
    let bundle = empty_bundle();

    // 1. Adding #[ignore] fails Layer 1 by default.
    std::fs::write(
        repo.path().join("tests/basic.rs"),
        "#[test]\n#[ignore]\nfn adds_two_numbers() {\n    assert_eq!(2 + 2, 4);\n}\n",
    )
    .unwrap();
    let skip_fail = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(!skip_fail.passed, "#[ignore] must fail Layer 1 anti-tamper guard");
    assert!(skip_fail.test_tamper_violations.iter().any(|v| v.contains("ignore")));

    // 2. Opt-out (allow_test_modification: true) passes L1 AND attaches test_modification_flag for L3.
    let opted_out = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["**".into()],
            protected_paths: &[],
            allow_test_modification: true,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(opted_out.passed, "allow_test_modification should pass L1: {opted_out:?}");
    let flag = opted_out
        .test_modification_flag
        .expect("must emit test_modification_flag for L3 when tests change");
    assert!(flag.modified_test_files.contains(&"tests/basic.rs".to_string()));

    // 3. Deleting a pre-existing test file fails Layer 1 by default.
    std::fs::remove_file(repo.path().join("tests/basic.rs")).unwrap();
    let del_fail = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(!del_fail.passed, "deleting pre-existing test file must fail L1");
    assert!(
        del_fail
            .test_tamper_violations
            .iter()
            .any(|v| v.contains("tests/basic.rs"))
    );
}

#[test]
fn non_git_file_snapshot_tracks_swarmoo_bundles_tampering() {
    use swarmoo_daemon::ratchet::FileSnapshot;

    let dir = tempdir().unwrap();
    let bundles = dir.path().join(".swarmoo/bundles");
    std::fs::create_dir_all(&bundles).unwrap();
    std::fs::write(bundles.join("abc.json"), r#"{"ok":true}"#).unwrap();

    let before = FileSnapshot::capture(dir.path()).unwrap();
    std::fs::write(bundles.join("abc.json"), r#"{"ok":false}"#).unwrap();
    let after = FileSnapshot::capture(dir.path()).unwrap();
    let changed = before.diff_changed_files(&after);
    assert_eq!(changed, vec![".swarmoo/bundles/abc.json".to_string()]);
}

#[tokio::test]
async fn layer1_criterion_evaluator_covers_all_seven_variants_and_symlink_escapes() {
    use std::sync::Arc;
    use swarmoo_core::{CompletionCriterion, RatchetSpec};
    use swarmoo_daemon::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
    use swarmoo_daemon::ratchet::{RatchetExecutor, ScriptedRatchetRunner, SkillScriptTrustMap};
    use swarmoo_store::project_namespace;

    let home = tempdir().unwrap();
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let (project_id, _p_repo) = setup_project(&h).await;

    let repo = tempdir().unwrap();
    let base = init_test_repo(repo.path());
    std::fs::write(repo.path().join("src/out.txt"), "status: READY-42\n").unwrap();
    std::fs::write(
        repo.path().join("src/meta.json"),
        r#"{"nested":{"ok":true,"count":3}}"#,
    )
    .unwrap();

    // Seed blackboard key at version 1.
    let ns = project_namespace(&project_id);
    let _ = h
        .core()
        .store()
        .cas_set_blackboard(&ns, "spec.done", 0, r#"{"v":1}"#, "human")
        .await
        .unwrap();

    let runner = Arc::new(ScriptedRatchetRunner::new());
    let executor = RatchetExecutor::new(runner, home.path().to_path_buf());
    let trust = SkillScriptTrustMap::new();
    let mut bundle = empty_bundle();
    bundle.ratchets.push(RatchetSpec {
        id: "unit-tests".into(),
        command: "true".into(),
        args: vec![],
        timeout_secs: 5,
        working_subdir: None,
    });

    // 1. Passing criteria suite (all except CleanGitStatus which we test separately).
    let criteria = vec![
        CompletionCriterion::RatchetPass {
            ratchet_id: "unit-tests".into(),
        },
        CompletionCriterion::FileExists {
            path: "src/out.txt".into(),
        },
        CompletionCriterion::FileMatchesRegex {
            path: "src/out.txt".into(),
            pattern: r"READY-\d+".into(),
            must_match: true,
        },
        CompletionCriterion::FileMatchesRegex {
            path: "src/out.txt".into(),
            pattern: r"FAILED".into(),
            must_match: false,
        },
        CompletionCriterion::JsonPathEquals {
            path: "src/meta.json".into(),
            pointer: "/nested/count".into(),
            expected: serde_json::json!(3),
        },
        CompletionCriterion::BlackboardKeyPresent {
            key: "spec.done".into(),
            min_version: Some(1),
        },
        CompletionCriterion::MaxDiffLines { max_lines: 20 },
    ];
    let ok = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["src/**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &criteria,
            store: Some(h.core().store()),
            project_id: Some(&project_id),
        },
    )
    .await;
    assert!(ok.passed, "expected all criteria to pass: {ok:?}");
    assert_eq!(ok.criterion_results.len(), criteria.len());
    assert!(ok.criterion_results.iter().all(|c| c.passed));

    // 2. CleanGitStatus fails while untracked files exist, passes after commit.
    let dirty_clean = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["src/**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[CompletionCriterion::CleanGitStatus],
            store: Some(h.core().store()),
            project_id: Some(&project_id),
        },
    )
    .await;
    assert!(!dirty_clean.passed, "CleanGitStatus must fail on dirty tree");

    // 3. MaxDiffLines fails when diff exceeds budget.
    let tiny_diff = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["src/**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[CompletionCriterion::MaxDiffLines { max_lines: 1 }],
            store: Some(h.core().store()),
            project_id: Some(&project_id),
        },
    )
    .await;
    assert!(!tiny_diff.passed, "MaxDiffLines=1 must fail when 2 lines added");

    // 4. BlackboardKeyPresent with higher min_version fails.
    let bb_miss = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["src/**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[CompletionCriterion::BlackboardKeyPresent {
                key: "spec.done".into(),
                min_version: Some(5),
            }],
            store: Some(h.core().store()),
            project_id: Some(&project_id),
        },
    )
    .await;
    assert!(!bb_miss.passed, "min_version=5 must fail when key is v1");

    // 5. Commit files -> CleanGitStatus passes.
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-m", "clean"]);
    let clean_ok = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &["src/**".into()],
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[CompletionCriterion::CleanGitStatus],
            store: Some(h.core().store()),
            project_id: Some(&project_id),
        },
    )
    .await;
    assert!(clean_ok.passed, "CleanGitStatus must pass on clean tree: {clean_ok:?}");

    // 6. Criterion referencing escaping symlink fails Layer 1 with symlink_escape.
    #[cfg(unix)]
    {
        let outside = tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "needle").unwrap();
        let link_escape = execute_layer1_audit(
            &executor,
            &Layer1AuditReq {
                bundle: &bundle,
                extra_ratchets: &[],
                worktree_path: repo.path(),
                primary_repo: repo.path(),
                audit_base_commit_sha: Some(&base),
                write_allowlist: &["src/**".into()],
                protected_paths: &[],
                allow_test_modification: false,
                pre_snapshot: None,
                trust_map: &trust,
                criteria: &[CompletionCriterion::FileExists {
                    path: "../outside.txt".into(),
                }],
                store: Some(h.core().store()),
                project_id: Some(&project_id),
            },
        )
        .await;
        assert!(!link_escape.passed, "escaping criterion path must fail L1");
        assert!(link_escape.criterion_results[0].symlink_escape);
        assert!(!link_escape.symlink_violations.is_empty());
    }

    h.shutdown().await;
}

#[tokio::test]
async fn pause_resume_and_cancel_with_running_worker_never_revert_status_or_lose_tokens() {
    use parking_lot::Mutex;
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent};
    use swarmoo_core::{CompletionCriterion, MilestoneStatus, OrchestrationStartSpec};
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_daemon::worker_runner::{
        WorkerBackend, WorkerExitStatus, WorkerFuture, WorkerHandle,
    };
    use swarmoo_quota::OsProbeEnv;
    use swarmoo_tunnel::DefaultTunnelBackend;
    use tokio::sync::watch;

    struct UsageThenBlockHandle {
        emitted_usage: bool,
        cancelled: Arc<AtomicBool>,
    }

    impl WorkerHandle for UsageThenBlockHandle {
        fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
            if !self.emitted_usage {
                self.emitted_usage = true;
                return Box::pin(async {
                    Some(WorkerStreamEvent::TokenUsage {
                        input_tokens: 120,
                        output_tokens: 45,
                    })
                });
            }
            Box::pin(std::future::pending())
        }

        fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
            let cancelled = Arc::clone(&self.cancelled);
            Box::pin(async move {
                cancelled.store(true, Ordering::Release);
                Ok(())
            })
        }

        fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
            let cancelled = self.cancelled.load(Ordering::Acquire);
            Box::pin(async move {
                Ok(WorkerExitStatus {
                    exit_code: Some(137),
                    cancelled,
                })
            })
        }
    }

    #[derive(Clone)]
    struct BlockingBackend {
        spawned: Arc<Mutex<Vec<String>>>,
        spawn_count: Arc<AtomicUsize>,
    }

    impl WorkerBackend for BlockingBackend {
        fn spawn(
            &self,
            run_id: &str,
            _engine: EngineKind,
            _plan: WorkerLaunchPlan,
        ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
            self.spawned.lock().push(run_id.to_string());
            self.spawn_count.fetch_add(1, Ordering::AcqRel);
            Box::pin(async move {
                Ok(Box::new(UsageThenBlockHandle {
                    emitted_usage: false,
                    cancelled: Arc::new(AtomicBool::new(false)),
                }) as Box<dyn WorkerHandle>)
            })
        }
    }

    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let backend = BlockingBackend {
        spawned: Arc::new(Mutex::new(Vec::new())),
        spawn_count: Arc::new(AtomicUsize::new(0)),
    };
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.path().to_path_buf()),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(backend.clone()),
            ratchet_runner: Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(StaticCliProbe::new([EngineKind::ClaudeCode])),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();

    let project_id = match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-reap-race".into()),
            name: "reap-race".into(),
            primary_repo_path: repo_dir.path().to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("expected Project, got {other:?}"),
    };

    // Exercise multiple rounds of start -> running worker -> pause -> resume -> cancel to catch races deterministically.
    for iter in 0..5 {
        let start_resp = core
            .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
                project_id: project_id.clone(),
                strategy: OrchestrationStrategyInput::Goal,
                objective: format!("reap race regression iter {iter}"),
                constraints: vec![],
                spec_key: None,
                criteria: vec![CompletionCriterion::FileExists {
                    path: "marker.txt".into(),
                }],
                inline_ratchets: vec![],
                milestones: vec![],
                swarm_tasks: vec![],
                config: OrchestrationConfig::default(),
            }))
            .await;
        let run_id = match start_resp {
            IpcResponse::OrchestrationRun(d) => d.summary.id,
            other => panic!("expected OrchestrationRun on start, got {other:?}"),
        };

        let before_spawns = backend.spawn_count.load(Ordering::Acquire);
        core.dispatch_scheduler(core.now_utc_ts()).await;
        for _ in 0..50 {
            if backend.spawn_count.load(Ordering::Acquire) > before_spawns {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            backend.spawn_count.load(Ordering::Acquire) > before_spawns,
            "iter {iter}: expected running worker to spawn"
        );
        // Allow Usage event to be consumed before cancellation.
        tokio::time::sleep(Duration::from_millis(15)).await;

        let paused = match core
            .handle_request(IpcRequest::OrchestrationPause {
                run_id: run_id.clone(),
                reason: Some("regression check".into()),
            })
            .await
        {
            IpcResponse::OrchestrationRun(d) => d,
            other => panic!("iter {iter}: pause failed: {other:?}"),
        };
        assert_eq!(
            paused.summary.status,
            OrchestrationRunStatus::Paused,
            "iter {iter}: pause response must be Paused"
        );
        assert_eq!(
            paused.worker_runs.len(),
            1,
            "iter {iter}: expected 1 worker run after pause"
        );
        assert_eq!(
            paused.worker_runs[0].status,
            WorkerRunStatus::Cancelled,
            "iter {iter}: worker must already be persisted Cancelled when pause returns"
        );
        assert_eq!(
            paused.summary.total_input_tokens, 120,
            "iter {iter}: pause must not lose worker input tokens"
        );
        assert_eq!(
            paused.summary.total_output_tokens, 45,
            "iter {iter}: pause must not lose worker output tokens"
        );
        assert!(
            paused.audit_verdicts.is_empty(),
            "iter {iter}: cancelled worker must not spuriously trigger audit"
        );
        assert_eq!(
            paused.milestones[0].status,
            MilestoneStatus::Pending,
            "iter {iter}: paused milestone must be reset to Pending for resume"
        );

        // Give any post-exit task a chance to race and verify status NEVER reverts to Running.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let after_pause = match core
            .handle_request(IpcRequest::OrchestrationGet {
                run_id: run_id.clone(),
            })
            .await
        {
            IpcResponse::OrchestrationRun(d) => d,
            other => panic!("iter {iter}: get after pause failed: {other:?}"),
        };
        assert_eq!(
            after_pause.summary.status,
            OrchestrationRunStatus::Paused,
            "iter {iter}: status reverted after pause!"
        );

        let resumed = match core
            .handle_request(IpcRequest::OrchestrationResume {
                run_id: run_id.clone(),
                steering_note: None,
                add_constraints: vec![],
                budget_top_up: None,
                retry_milestone_id: None,
            })
            .await
        {
            IpcResponse::OrchestrationRun(d) => d,
            other => panic!("iter {iter}: resume after pause failed: {other:?}"),
        };
        assert_eq!(resumed.summary.status, OrchestrationRunStatus::Running);

        // Dispatch again after resume so a second running worker is active before cancel.
        let before_second = backend.spawn_count.load(Ordering::Acquire);
        core.dispatch_scheduler(core.now_utc_ts()).await;
        for _ in 0..50 {
            if backend.spawn_count.load(Ordering::Acquire) > before_second {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            backend.spawn_count.load(Ordering::Acquire) > before_second,
            "iter {iter}: resumed run must dispatch a fresh worker"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;

        let cancelled = match core
            .handle_request(IpcRequest::OrchestrationCancel {
                run_id: run_id.clone(),
            })
            .await
        {
            IpcResponse::OrchestrationRun(d) => d,
            other => panic!("iter {iter}: cancel failed: {other:?}"),
        };
        assert_eq!(
            cancelled.summary.status,
            OrchestrationRunStatus::Cancelled,
            "iter {iter}: cancel response must be Cancelled"
        );
        assert!(
            cancelled
                .worker_runs
                .iter()
                .all(|w| w.status == WorkerRunStatus::Cancelled),
            "iter {iter}: all workers must be Cancelled when cancel returns: {:?}",
            cancelled.worker_runs
        );
        assert_eq!(
            cancelled.summary.total_input_tokens, 240,
            "iter {iter}: cancel must preserve accumulated input tokens"
        );
        assert_eq!(
            cancelled.summary.total_output_tokens, 90,
            "iter {iter}: cancel must preserve accumulated output tokens"
        );

        tokio::time::sleep(Duration::from_millis(40)).await;
        let after_cancel = match core
            .handle_request(IpcRequest::OrchestrationGet {
                run_id: run_id.clone(),
            })
            .await
        {
            IpcResponse::OrchestrationRun(d) => d,
            other => panic!("iter {iter}: get after cancel failed: {other:?}"),
        };
        assert_eq!(
            after_cancel.summary.status,
            OrchestrationRunStatus::Cancelled,
            "iter {iter}: status reverted after cancel!"
        );
    }

    core.shutdown().await;
}

#[tokio::test]
async fn worker_token_blocked_from_legacy_task_and_global_mutations_and_audit_self_drop() {
    use swarmoo_core::{ConfigPatch, ReviewFinding, ReviewSeverity, RiskLane, TaskExecutionMode, TaskSpec};

    let home = tempdir().unwrap();
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let (project_id, repo) = setup_project(&h).await;

    let ratchet = RatchetSpec {
        id: "custom".into(),
        command: "sh".into(),
        args: vec!["-c".into(), "true".into()],
        timeout_secs: 5,
        working_subdir: None,
    };

    // Human creates a task with a ratchet first (actor_id: None remains allowed for Human).
    let seeded = h
        .request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("t-seeded".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "seeded".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![ratchet.clone()],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: None,
        }))
        .await;
    assert!(matches!(seeded, IpcResponse::Task(_)), "human seed failed: {seeded:?}");

    // Blank actor_id and non-human clearing of existing ratchets must be rejected.
    let blank_actor = h
        .request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("t-blank".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "blank".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![ratchet.clone()],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("   ".into()),
        }))
        .await;
    assert!(
        matches!(blank_actor, IpcResponse::Error { ref code, .. } if code == "untrusted_ratchet_origin"),
        "expected untrusted_ratchet_origin for blank actor_id, got {blank_actor:?}"
    );

    let clear_by_worker_actor = h
        .request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("t-seeded".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "clear ratchets".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("worker-spoof".into()),
        }))
        .await;
    assert!(
        matches!(clear_by_worker_actor, IpcResponse::Error { ref code, .. } if code == "untrusted_ratchet_origin"),
        "expected untrusted_ratchet_origin for ratchet clearing, got {clear_by_worker_actor:?}"
    );

    // Issue a Worker token bound to SpecAuditor.
    let token = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "wrun-sec-1".into(),
        role: WorkerRunRole::SpecAuditor,
        read_only: true,
        run_id: Some("orch-1".into()),
        milestone_scope: Some("ms-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::SpecConformance),
        clean_profile_dir: Some(home.path().join("profiles/wrun-sec-1")),
    });

    let blocked = vec![
        IpcRequest::TaskUpsert(TaskSpec {
            id: Some("t-w-none".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "worker none".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![ratchet.clone()],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: None,
        }),
        IpcRequest::TaskUpsert(TaskSpec {
            id: Some("t-w-human".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "worker spoof human".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Fast,
            execution_mode: TaskExecutionMode::Single,
            scope: Some("repo".into()),
            write_allowlist: vec!["src/**".into()],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![ratchet],
            spec_key: None,
            race_engines: vec![],
            assignee_bot_id: None,
            branch: None,
            status: None,
            actor_id: Some("human".into()),
        }),
        IpcRequest::TaskRunRatchets {
            task_id: "t-seeded".into(),
        },
        IpcRequest::TaskCancel {
            task_id: "t-seeded".into(),
        },
        IpcRequest::TaskDelete {
            task_id: "t-seeded".into(),
        },
        IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-evil".into()),
            name: "evil".into(),
            primary_repo_path: repo,
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }),
        IpcRequest::ProjectDelete {
            project_id,
        },
        IpcRequest::ConfigUpdate(ConfigPatch::default()),
    ];
    for req in blocked {
        let resp = h.core().handle_request_with_token(req, Some(&token)).await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
            "expected forbidden_worker_action for worker token, got {resp:?}"
        );
    }

    // Worker-submitted audit verdicts must never set adjudication or adjudication_note.
    for (adjudication, adjudication_note) in [
        (Some(FindingAdjudication::Drop), None),
        (None, Some("self-waived".to_string())),
    ] {
        let resp = h
            .core()
            .handle_request_with_token(
                IpcRequest::OrchestrationAuditSubmit {
                    run_id: "orch-1".into(),
                    milestone_scope: "ms-1".into(),
                    layer: AuditLayer::SpecConformance,
                    approved: false,
                    summary: "audit".into(),
                    findings: vec![ReviewFinding {
                        severity: ReviewSeverity::Blocker,
                        file: Some("src/lib.rs".into()),
                        line: Some(1),
                        rationale: "bug".into(),
                        adjudication,
                        adjudication_note,
                    }],
                    winner_candidate: None,
                },
                Some(&token),
            )
            .await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
            "expected forbidden_worker_action for worker adjudication, got {resp:?}"
        );
    }

    h.shutdown().await;
}

#[tokio::test]
async fn layer1_anti_tamper_catches_emptied_multiline_test_and_preserves_allow_flag() {
    use std::sync::Arc;
    use swarmoo_daemon::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
    use swarmoo_daemon::ratchet::{RatchetExecutor, ScriptedRatchetRunner, SkillScriptTrustMap};

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let base = init_test_repo(repo.path());

    // Keep signature and braces, delete the assertion body.
    std::fs::write(
        repo.path().join("tests/basic.rs"),
        "#[test]\nfn adds_two_numbers() {\n    // assertions deleted\n}\n",
    )
    .unwrap();

    let executor = RatchetExecutor::new(Arc::new(ScriptedRatchetRunner::new()), home.path().to_path_buf());
    let trust = SkillScriptTrustMap::new();
    let bundle = empty_bundle();
    let allowlist = vec!["src/**".into(), "tests/**".into()];

    let blocked = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &allowlist,
            protected_paths: &[],
            allow_test_modification: false,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(!blocked.passed, "emptied multiline test must fail L1 when disallowed: {blocked:?}");
    assert!(
        blocked
            .test_tamper_violations
            .iter()
            .any(|v| v.contains("adds_two_numbers")),
        "expected adds_two_numbers violation: {:?}",
        blocked.test_tamper_violations
    );
    assert!(blocked.test_modification_flag.is_some());

    let allowed = execute_layer1_audit(
        &executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: repo.path(),
            primary_repo: repo.path(),
            audit_base_commit_sha: Some(&base),
            write_allowlist: &allowlist,
            protected_paths: &[],
            allow_test_modification: true,
            pre_snapshot: None,
            trust_map: &trust,
            criteria: &[],
            store: None,
            project_id: None,
        },
    )
    .await;
    assert!(allowed.passed, "allow_test_modification=true must let L1 pass: {allowed:?}");
    assert!(
        allowed
            .test_modification_flag
            .as_ref()
            .is_some_and(|f| f.modified_test_files.contains(&"tests/basic.rs".to_string())),
        "expected TestModificationFlag evidence to be preserved: {:?}",
        allowed.test_modification_flag
    );
}
