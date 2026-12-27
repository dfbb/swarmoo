use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, BotSpawnSpec, BotState, CapabilityBinding,
    CapabilityKind, ConfigPatch, EngineKind, FindingAdjudication, InboxCategory, InboxNew,
    InboxScope, InboxStatus, IpcRequest, IpcResponse, JrpgTheme, ModelSlot,
    PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER, PowCommandResult, PowEvidence, ProjectSpec,
    RatchetSpec, ResetCardHookConfig, ReviewFinding, ReviewSeverity, RiskLane, SafetyMode,
    SkillActivationMode, SkillBindingEntry, SleepytokenConfig, SleepytokenSourcesConfig,
    TaskExecutionMode, TaskSpec, TaskStatus, VersionPin, WorkerRunRole,
};
use swarmoo_daemon::DaemonOptions;
use swarmoo_daemon::harness::DaemonHarness;
use swarmoo_daemon::service::render_service_unit;
use swarmoo_daemon::worker_runner::{ScriptedWorkerRun, WorkerExitStatus};
use swarmoo_cli_adapter::WorkerStreamEvent;
use swarmoo_quota::{FixtureProbeEnv, OsProbeEnv, QuotaRoots};
use swarmoo_store::EventNew;
use swarmoo_tunnel::DefaultTunnelBackend;

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    fs::write(
        dir.join("workspace.yaml"),
        "write_allowlist:\n  - \"src/**\"\n  - \"tests/**\"\n",
    )
    .unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["add", "."][..],
        &["commit", "-m", "init"][..],
    ] {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }
}

async fn upsert_default_project(h: &DaemonHarness, repo: &Path, safety_mode: SafetyMode) -> String {
    let resp = h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-1".into()),
            name: "demo".into(),
            primary_repo_path: repo.to_path_buf(),
            readonly_repos: vec![],
            safety_mode,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: true,
        }))
        .await;
    match resp {
        IpcResponse::Project(p) => p.id,
        other => panic!("unexpected response: {other:?}"),
    }
}

fn empty_task_spec(project_id: String, id: Option<&str>, title: &str) -> TaskSpec {
    TaskSpec {
        id: id.map(str::to_owned),
        project_id,
        swarm_id: None,
        title: title.into(),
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
        status: None,
    }
}

#[tokio::test]
async fn project_upsert_creates_single_admin_and_human_soft_preempts_and_ctrl_c_bypasses() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;

    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    // Calling ProjectUpsert again must keep strictly 1 resident Admin Bot.
    upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let bots = h.core().store().list_bots(Some(&project_id)).unwrap();
    let admins: Vec<_> = bots.iter().filter(|b| b.role == BotRole::Admin).collect();
    assert_eq!(admins.len(), 1);
    let admin_id = admins[0].id.clone();

    // Spawn a Worker Bot.
    let worker_id = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("worker-1".into()),
            project_id: project_id.clone(),
            nickname: Some("Bob".into()),
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("task-1".into()),
            branch: Some("feat/task-1".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("spawn failed: {other:?}"),
    };

    // Un-mentioned Chat routes to resident Admin at Human priority.
    let _ = h
        .core()
        .handle_request(IpcRequest::ChatPost {
            project_id: project_id.clone(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "status please".into(),
        })
        .await;

    // Enqueue a lower-priority Worker event BEFORE a Human @Bob mention.
    h.core()
        .store()
        .enqueue_event(EventNew {
            dedup_key: "low:worker-1".into(),
            kind: "prompt".into(),
            target_bot_id: Some(worker_id.clone()),
            priority: PRIORITY_WORKER,
            payload_json: serde_json::json!({"text": "low priority work"}).to_string(),
            created_at: 1,
        })
        .await
        .unwrap();

    let _ = h
        .core()
        .handle_request(IpcRequest::ChatPost {
            project_id: project_id.clone(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "@Bob stop and fix tests".into(),
        })
        .await;

    // Dispatch once: Human prompt for Admin or Bob runs first; Worker's low-priority task stays behind.
    let now = Utc::now().timestamp() + 10;
    let d1 = h.core().dispatch_next_event(now).await.unwrap();
    let d2 = h.core().dispatch_next_event(now + 1).await.unwrap();
    assert!(d1.is_some() && d2.is_some());
    let bob_sent = String::from_utf8_lossy(&h.pty().sent_bytes(&worker_id)).into_owned();
    assert!(bob_sent.contains("stop and fix tests"), "bob_sent={bob_sent:?}");
    assert!(!bob_sent.contains("low priority work"), "human must soft-preempt lower priority");
    let admin_sent = String::from_utf8_lossy(&h.pty().sent_bytes(&admin_id)).into_owned();
    assert!(admin_sent.contains("status please"));

    // Ctrl+C hard interrupt bypasses event_queue immediately.
    let _ = h
        .core()
        .handle_request(IpcRequest::PtyInput {
            bot_id: worker_id.clone(),
            bytes: vec![0x03],
        })
        .await;
    assert!(h.pty().sent_bytes(&worker_id).ends_with(&[0x03]));

    // WaitingHuman guard defers queued injection without typing over prompt.
    let _ = h
        .core()
        .handle_request(IpcRequest::BotHookReport {
            bot_id: worker_id.clone(),
            state_hint: BotState::WaitingHuman,
        })
        .await;
    let before_len = h.pty().sent_bytes(&worker_id).len();
    assert!(h.core().dispatch_next_event(now + 2).await.unwrap().is_none());
    assert_eq!(h.pty().sent_bytes(&worker_id).len(), before_len);
}

#[tokio::test]
async fn restart_recovers_pending_and_inflight_events_without_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);

    {
        let h = DaemonHarness::start(home.clone()).await;
        upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
        let store = h.core().store();
        let enq1 = store
            .enqueue_event(EventNew {
                dedup_key: "dup-key-1".into(),
                kind: "prompt".into(),
                target_bot_id: Some("admin-proj-1".into()),
                priority: PRIORITY_ADMIN,
                payload_json: serde_json::json!({"text": "recover me"}).to_string(),
                created_at: 10,
            })
            .await
            .unwrap();
        let enq2 = store
            .enqueue_event(EventNew {
                dedup_key: "dup-key-1".into(),
                kind: "prompt".into(),
                target_bot_id: Some("admin-proj-1".into()),
                priority: PRIORITY_ADMIN,
                payload_json: serde_json::json!({"text": "recover me"}).to_string(),
                created_at: 11,
            })
            .await
            .unwrap();
        assert!(enq1.inserted);
        assert!(!enq2.inserted);
        // Leave event in `processing` state simulating crash mid-flight.
        let dequeued = store.dequeue_next_event(10).await.unwrap().unwrap();
        assert_eq!(dequeued.dedup_key, "dup-key-1");
        h.shutdown().await;
    }

    let h2 = DaemonHarness::start(home).await;
    let count = h2.core().dispatch_next_event(20).await.unwrap();
    assert_eq!(count.as_deref(), Some("dup-key-1"));
    assert!(h2.core().dispatch_next_event(21).await.unwrap().is_none());
    let admin_sent = String::from_utf8_lossy(&h2.pty().sent_bytes("admin-proj-1")).into_owned();
    assert_eq!(admin_sent.matches("recover me").count(), 1);
}

#[tokio::test]
async fn unified_roles_enforce_worktree_profile_and_readonly_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Project upsert auto-creates a resident Admin on the primary repo with full profile.
    let bots = h.core().store().list_bots(Some(&project_id)).unwrap();
    let admin = bots.iter().find(|b| b.role == BotRole::Admin).unwrap();
    assert!(!admin.bare_profile);
    assert!(admin.worktree_path.is_none());

    // Planner: read-only, full profile, runs on primary repo (no isolated worktree).
    let planner = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("planner-1".into()),
            project_id: project_id.clone(),
            nickname: Some("PlanBot".into()),
            avatar_id: None,
            engine: EngineKind::ClaudeCode,
            role: BotRole::Planner,
            model_slot: BotRole::Planner.default_model_slot(),
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: BotRole::Planner.default_bare_profile(),
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        IpcResponse::Bot(b) => b,
        other => panic!("Planner spawn failed: {other:?}"),
    };
    assert_eq!(planner.model_slot, ModelSlot::Planner);
    assert!(!planner.bare_profile);
    assert!(planner.worktree_path.is_none());
    let planner_git_verdict = h
        .core()
        .handle_request(IpcRequest::ShimCheck {
            bot_id: planner.id.clone(),
            program: "git".into(),
            args: vec!["commit".into(), "-m".into(), "nope".into()],
            cwd: repo.clone(),
        })
        .await;
    assert!(matches!(
        planner_git_verdict,
        IpcResponse::ShimVerdict { allow: false, .. }
    ));

    // Worker: bare profile, isolated worktree, torn down on accepted review.
    let worker = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("worker-role-1".into()),
            project_id: project_id.clone(),
            nickname: Some("BuildBot".into()),
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: BotRole::Worker.default_model_slot(),
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: BotRole::Worker.default_bare_profile(),
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        IpcResponse::Bot(b) => b,
        other => panic!("Worker spawn failed: {other:?}"),
    };
    assert!(worker.bare_profile);
    let wt = worker.worktree_path.clone().expect("worker should get worktree");
    assert!(wt.exists());

    // Reviewer: read-only, bare profile, primary repo.
    let reviewer = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("reviewer-role-1".into()),
            project_id: project_id.clone(),
            nickname: Some("RevBot".into()),
            avatar_id: None,
            engine: EngineKind::Agy,
            role: BotRole::Reviewer,
            model_slot: BotRole::Reviewer.default_model_slot(),
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: BotRole::Reviewer.default_bare_profile(),
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        IpcResponse::Bot(b) => b,
        other => panic!("Reviewer spawn failed: {other:?}"),
    };
    assert!(reviewer.bare_profile);
    assert!(reviewer.worktree_path.is_none());
    let rev_git_verdict = h
        .core()
        .handle_request(IpcRequest::ShimCheck {
            bot_id: reviewer.id.clone(),
            program: "git".into(),
            args: vec!["commit".into(), "-m".into(), "nope".into()],
            cwd: repo.clone(),
        })
        .await;
    assert!(matches!(
        rev_git_verdict,
        IpcResponse::ShimVerdict { allow: false, .. }
    ));

    // Track-1 bot task: PoW advances InProgress -> Ratcheting, then structured review completes.
    let task = match h
        .core()
        .handle_request(IpcRequest::TaskUpsert(TaskSpec {
            assignee_bot_id: Some(worker.id.clone()),
            status: Some(TaskStatus::InProgress),
            ..empty_task_spec(project_id.clone(), Some("t-roles"), "verify role teardown")
        }))
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("TaskUpsert failed: {other:?}"),
    };
    let pow = h
        .core()
        .handle_request(IpcRequest::TaskSubmitPow {
            task_id: task.id.clone(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "ok".into(),
                }],
                diff_stat: "0 files".into(),
                notes: None,
                ratchets: vec![],
            },
        })
        .await;
    assert!(matches!(pow, IpcResponse::Task(t) if t.status == TaskStatus::Ratcheting));
    h.tick().await;
    let t_after_ratchet = h.core().store().get_task(&task.id).unwrap().unwrap();
    assert_eq!(t_after_ratchet.status, TaskStatus::ReadyForReview);
    let verdict = h
        .core()
        .handle_request(IpcRequest::TaskReviewSubmit {
            task_id: task.id,
            reviewer_id: Some(reviewer.id.clone()),
            winner_candidate: None,
            summary: "lgtm".into(),
            findings: vec![],
        })
        .await;
    assert!(matches!(
        verdict,
        IpcResponse::Task(t) if t.status == TaskStatus::Done
    ));
}

#[tokio::test]
async fn pow_gate_and_heterogeneous_review_cap_rework_at_one() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let worker_id = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("coder-1".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("feat-pow".into()),
            branch: Some("feat/pow".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("{other:?}"),
    };
    let task_id = match h
        .core()
        .handle_request(IpcRequest::TaskUpsert(TaskSpec {
            assignee_bot_id: Some(worker_id.clone()),
            write_allowlist: vec!["src/**".into(), "tests/**".into()],
            branch: Some("feat/pow".into()),
            status: Some(TaskStatus::InProgress),
            ..empty_task_spec(project_id.clone(), Some("task-pow"), "Verify PoW")
        }))
        .await
    {
        IpcResponse::Task(t) => t.id,
        other => panic!("{other:?}"),
    };

    // Valid edit + Track-1 PoW transitions InProgress -> Ratcheting -> ReadyForReview.
    let wt = h
        .core()
        .store()
        .get_bot(&worker_id)
        .unwrap()
        .unwrap()
        .worktree_path
        .unwrap();
    fs::write(wt.join("src/lib.rs"), "pub fn ok() -> bool { true }\npub fn added() {}\n").unwrap();
    let ok = h
        .core()
        .handle_request(IpcRequest::TaskSubmitPow {
            task_id: task_id.clone(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "passed".into(),
                }],
                diff_stat: "src/lib.rs | 1 +".into(),
                notes: None,
                ratchets: vec![],
            },
        })
        .await;
    assert!(matches!(ok, IpcResponse::Task(ref t) if t.status == TaskStatus::Ratcheting), "unexpected: {ok:?}");
    h.tick().await;
    let task = h.core().store().get_task(&task_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::ReadyForReview);

    // BLOCKER without file+line is rejected via IPC TaskReviewSubmit.
    let no_line = h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: task_id.clone(),
            reviewer_id: Some("rev-test".into()),
            winner_candidate: None,
            summary: "bad".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: None,
                line: None,
                rationale: "looks buggy".into(),
                adjudication: None,
                adjudication_note: None,
            }],
        })
        .await;
    assert!(matches!(no_line, IpcResponse::Error { code, .. } if code == "invalid_blocker_finding"));

    // Round 1 blocking finding (+ non-blocking NIT) -> automatic rework.
    let r1 = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: task_id.clone(),
            reviewer_id: Some("rev-test".into()),
            winner_candidate: None,
            summary: "needs fix".into(),
            findings: vec![
                ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(2),
                    rationale: "missing doc and edge check".into(),
                    adjudication: None,
                    adjudication_note: None,
                },
                ReviewFinding {
                    severity: ReviewSeverity::Nit,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "prefer concise comment".into(),
                    adjudication: None,
                    adjudication_note: None,
                },
            ],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("expected Task on r1, got {other:?}"),
    };
    assert_eq!(r1.status, TaskStatus::Rework);
    assert_eq!(r1.review_rounds, 1);

    // Simulate task returning to Reviewing for round 2.
    let mut t2 = r1;
    t2.status = TaskStatus::Reviewing;
    h.core().store().upsert_task(t2).await.unwrap();

    // Round 2 blocking finding -> cap exceeded -> escalated to Global User Inbox.
    let r2 = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: task_id.clone(),
            reviewer_id: Some("rev-test".into()),
            winner_candidate: None,
            summary: "still broken".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: Some("src/lib.rs".into()),
                line: Some(2),
                rationale: "still broken on empty input".into(),
                adjudication: None,
                adjudication_note: None,
            }],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("expected Task on r2, got {other:?}"),
    };
    assert_eq!(r2.status, TaskStatus::Escalated);
    let blockers = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(blockers.iter().any(|i| i.category == InboxCategory::Blocker));

    // Human Dropping the false-positive BLOCKER promotes task straight to Done.
    let dropped = match h
        .request(IpcRequest::TaskAdjudicateFinding {
            task_id: task_id.clone(),
            round: 2,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("verified safe".into()),
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("adjudicate failed: {other:?}"),
    };
    assert_eq!(dropped.status, TaskStatus::Done);
}

#[tokio::test]
async fn stdout_error_text_does_not_trip_circuit_breaker_and_project_upsert_defaults_no_admin() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;

    // ProjectUpsert defaults to spawn_admin: false (clean break).
    let no_admin_proj = match h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-no-admin".into()),
            name: "noadmin".into(),
            primary_repo_path: repo.clone(),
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
        other => panic!("{other:?}"),
    };
    assert!(h.core().store().list_bots(Some(&no_admin_proj)).unwrap().is_empty());

    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    for _ in 0..5 {
        h.pty().emit_output(
            "admin-proj-1",
            swarmoo_pty::PtyOutputMsg::Data(b"error[E0308]: mismatched types\n".to_vec()),
        );
    }
    h.tick().await;
    let bot = h.core().store().get_bot("admin-proj-1").unwrap().unwrap();
    assert_ne!(
        bot.state,
        BotState::Error,
        "stdout error regex breaker must be deleted"
    );
    let _ = project_id;
}

#[tokio::test]
async fn shim_check_holds_in_tiered_allows_in_yolo_and_denies_in_readonly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let wt = repo.clone();
    let core_for_shim = Arc::clone(h.core());
    let shim_task = tokio::spawn(async move {
        core_for_shim
            .handle_request(IpcRequest::ShimCheck {
                bot_id: "admin-proj-1".into(),
                program: "git".into(),
                args: vec!["push".into(), "origin".into(), "main".into()],
                cwd: wt,
            })
            .await
    });

    // Wait briefly for approval item to appear in Global User Inbox.
    let approval_id = {
        let mut found = None;
        for _ in 0..50 {
            let items = h
                .core()
                .store()
                .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
                .unwrap();
            if let Some(it) = items.into_iter().find(|i| i.category == InboxCategory::Approval) {
                assert_eq!(it.target_bot_id.as_deref(), Some("admin-proj-1"));
                found = Some(it.id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        found.expect("ShimCheck must create pending approval item")
    };

    let _ = h
        .core()
        .handle_request(IpcRequest::InboxResolve {
            item_id: approval_id,
            approved: true,
            note: Some("go ahead".into()),
        })
        .await;
    match shim_task.await.unwrap() {
        IpcResponse::ShimVerdict {
            allow, extra_args, ..
        } => {
            assert!(allow);
            assert!(extra_args.iter().any(|a| a.contains("core.hooksPath=/dev/null")));
        }
        other => panic!("unexpected verdict: {other:?}"),
    }

    // Yolo per-Bot override auto-allows guarded commands.
    let _ = h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("yolo-1".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Pi,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: Some(SafetyMode::Yolo),
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await;
    match h
        .core()
        .handle_request(IpcRequest::ShimCheck {
            bot_id: "yolo-1".into(),
            program: "git".into(),
            args: vec!["push".into()],
            cwd: repo.clone(),
        })
        .await
    {
        IpcResponse::ShimVerdict { allow, .. } => assert!(allow),
        other => panic!("unexpected yolo verdict: {other:?}"),
    }

    // ReadOnly Reviewer immediately denies mutating commands.
    let _ = h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("rev-1".into()),
            project_id,
            nickname: None,
            avatar_id: None,
            engine: EngineKind::ClaudeCode,
            role: BotRole::Reviewer,
            model_slot: ModelSlot::Reviewer,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await;
    match h
        .core()
        .handle_request(IpcRequest::ShimCheck {
            bot_id: "rev-1".into(),
            program: "git".into(),
            args: vec!["commit".into(), "-m".into(), "bad".into()],
            cwd: repo,
        })
        .await
    {
        IpcResponse::ShimVerdict { allow, .. } => assert!(!allow),
        other => panic!("unexpected readonly verdict: {other:?}"),
    }
}

#[tokio::test]
async fn quota_hot_handoff_sleepytoken_and_context_rotation() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    fs::write(
        repo.join("IDEAS.md"),
        "- [ ] Add caching helper using key sk-1234567890abcdefghij\n",
    )
    .unwrap();
    for args in [&["add", "IDEAS.md"][..], &["commit", "-m", "ideas"][..]] {
        assert!(Command::new("git").args(args).current_dir(&repo).output().unwrap().status.success());
    }

    let now = Utc.with_ymd_and_hms(2026, 12, 26, 10, 0, 0).unwrap();
    let codex_home = tmp.path().join("codex-a");
    let codex_b = tmp.path().join("codex-b");
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
    fs::create_dir_all(&codex_b).unwrap();
    let reset_epoch = (now + chrono::Duration::minutes(90)).timestamp();
    let line = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "rate_limits": {
                "primary": { "used_percent": 30.0, "window_minutes": 300, "resets_at": reset_epoch },
                "secondary": { "used_percent": 20.0, "window_minutes": 10080, "resets_at": reset_epoch + 86400 }
            }
        }
    });
    fs::write(codex_home.join("sessions/a.jsonl"), format!("{line}\n")).unwrap();

    let probe = FixtureProbeEnv::new(
        now,
        QuotaRoots {
            codex_homes: vec![codex_home.clone(), codex_b],
            claude_config_dirs: vec![],
            agy_bin: Some("agy".into()),
        },
    );

    let h = DaemonHarness::start_with_options(
        tmp.path().join("home"),
        Arc::new(probe),
        Arc::new(DefaultTunnelBackend),
        DaemonOptions {
            submit_delay: Duration::ZERO,
            enable_os_inhibit: false,
            context_budget_tokens: 400,
            ..Default::default()
        },
    )
    .await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Sleepytoken OFF by default returns skipped.
    match h
        .core()
        .handle_request(IpcRequest::SleepytokenTick {
            project_id: project_id.clone(),
        })
        .await
    {
        IpcResponse::Sleepytoken(res) => assert!(!res.ran),
        other => panic!("{other:?}"),
    }

    // Enable Sleepytoken with repo_docs and probe quota.
    let _ = h
        .core()
        .handle_request(IpcRequest::ConfigUpdate(ConfigPatch {
            sleepytoken: Some(SleepytokenConfig {
                enabled: true,
                max_reset_window_secs: 7200,
                min_remaining_pct: 20.0,
                tier1_only: true,
                sources: SleepytokenSourcesConfig {
                    repo_docs: true,
                    ..Default::default()
                },
            }),
            reset_card_hooks: Some(vec![ResetCardHookConfig {
                engine: EngineKind::Codex,
                account_profile: None,
                command: "/bin/true".into(),
                args: vec![],
                trigger_remaining_pct: 90.0,
                trigger_window: "5h".into(),
                cooldown_secs: 300,
            }]),
            ..Default::default()
        }))
        .await;
    assert!(matches!(
        h.core().handle_request(IpcRequest::QuotaProbeNow).await,
        IpcResponse::Quota(_)
    ));

    match h
        .core()
        .handle_request(IpcRequest::SleepytokenTick {
            project_id: project_id.clone(),
        })
        .await
    {
        IpcResponse::Sleepytoken(res) => {
            assert!(res.ran);
            assert!(res.branch.as_deref().unwrap().starts_with("sleepytoken/"));
            assert!(
                !res.candidate_text
                    .as_deref()
                    .unwrap()
                    .contains("sk-1234567890")
            );
        }
        other => panic!("sleepytoken failed: {other:?}"),
    }

    // Spawn a Worker, edit file, run Hot Handoff onto same Worktree branch.
    let worker_id = match h
        .core()
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-handoff".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: Some("a".into()),
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("ho-wt".into()),
            branch: Some("feat/ho".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("{other:?}"),
    };
    let wt_path = h
        .core()
        .store()
        .get_bot(&worker_id)
        .unwrap()
        .unwrap()
        .worktree_path
        .unwrap();
    fs::write(wt_path.join("src/progress.rs"), "pub fn step() {}\n").unwrap();

    // Emit a rate-limit banner on the worker's PTY -> Scheduler tick triggers automatic Hot Handoff.
    h.pty().emit_output(
        &worker_id,
        swarmoo_pty::PtyOutputMsg::Data(b"HTTP 429 rate limit exceeded\n".to_vec()),
    );
    h.tick().await;

    let replacement = h
        .core()
        .store()
        .list_bots(Some(&project_id))
        .unwrap()
        .into_iter()
        .find(|b| b.id != worker_id && b.nickname.ends_with("-ho"))
        .expect("automatic Hot Handoff must spawn replacement bot");
    let next_id = replacement.id.clone();
    assert_eq!(replacement.worktree_path.as_deref(), Some(wt_path.as_path()));
    assert!(
        h.pty()
            .sent_bytes(&next_id)
            .windows(10)
            .any(|w| w == b"handoff.md" || w == b"## Handoff")
    );

    // Exceeding ~60% of context_budget_tokens triggers automatic context rotation on tick.
    let big_output = "a".repeat(1200);
    h.pty().emit_output(
        &next_id,
        swarmoo_pty::PtyOutputMsg::Data(big_output.into_bytes()),
    );
    h.tick().await;
    assert!(h.pty().kills(&next_id) >= 1, "context rotation must recycle old PTY");

    // InboxSend smoke check for zero-egress local store.
    let _ = h
        .core()
        .handle_request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some(project_id),
            sender_bot_id: None,
            category: InboxCategory::Decision,
            payload_json: "{}".into(),
            pow_evidence_json: None,
            priority: PRIORITY_HUMAN,
        }))
        .await;
}

#[tokio::test]
async fn anti_sleep_tracks_active_bots_and_service_descriptors_are_valid() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    assert!(h.core().anti_sleep_active());
    let _ = h
        .core()
        .handle_request(IpcRequest::BotTeardown {
            bot_id: format!("admin-{project_id}"),
        })
        .await;
    assert!(!h.core().anti_sleep_active());

    let linux = render_service_unit("linux", Path::new("/usr/local/bin/swarmoo"), h.core().paths());
    assert!(linux.content.contains("ExecStart=/usr/local/bin/swarmoo daemon run"));
    let mac = render_service_unit("macos", Path::new("/usr/local/bin/swarmoo"), h.core().paths());
    assert!(mac.content.contains("<key>KeepAlive</key>"));
    let win = render_service_unit("windows", Path::new(r"C:\swarmoo\swarmoo.exe"), h.core().paths());
    assert!(win.content.contains("daemon run"));
}

#[tokio::test]
async fn ipc_server_supports_persistent_rpc_and_pty_attach_ipc_frames() {
    use swarmoo_core::IpcEvent;
    use swarmoo_daemon::run_server_loop;
    use tokio::sync::watch;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let bot_id = format!("admin-{project_id}");

    let (stop_tx, stop_rx) = watch::channel(false);
    let core = Arc::clone(h.core());
    let sock = core.paths().ipc_socket();
    let server = tokio::spawn(async move {
        let _ = run_server_loop(core, stop_rx).await;
    });
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Unified Local IPC Session: SubscribeEvents receives live events BEFORE any PtyAttach,
    // and multiplexes typed RPCs + PTY streaming on the exact same socket.
    let mut session = swarmoo_core::IpcSession::connect(&sock).await.unwrap();
    session.subscribe_events().await.unwrap();
    assert!(matches!(
        session.request(IpcRequest::Ping).await.unwrap(),
        IpcResponse::Ack { .. }
    ));
    assert!(matches!(
        session.request(IpcRequest::GetSnapshot).await.unwrap(),
        IpcResponse::Snapshot(_)
    ));

    // Pre-attach live event push works immediately (fixes 0-Bot TUI & pre-attach GUI blindness).
    let _ = session
        .request(IpcRequest::ChatPost {
            project_id: project_id.clone(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "pre-attach live event".into(),
        })
        .await
        .unwrap();
    let pre_ev = tokio::time::timeout(Duration::from_secs(2), session.recv_event())
        .await
        .expect("must receive ChatMessageAdded before any PtyAttach")
        .unwrap();
    assert!(matches!(pre_ev, IpcEvent::ChatMessageAdded(_)));

    // PtyAttach on the same multiplexed session delivers Ack + PtySnapshot event.
    assert!(matches!(
        session
            .request(IpcRequest::PtyAttach {
                bot_id: bot_id.clone(),
                cols: 80,
                rows: 24,
            })
            .await
            .unwrap(),
        IpcResponse::Ack { .. }
    ));
    let mut saw_snap = false;
    for _ in 0..8 {
        if let Ok(Some(IpcEvent::PtySnapshot {
            bot_id: id,
            cols: 80,
            rows: 24,
            ..
        })) = tokio::time::timeout(Duration::from_secs(2), session.recv_event()).await
            && id == bot_id
        {
            saw_snap = true;
            break;
        }
    }
    assert!(saw_snap, "expected PtySnapshot event on unified IpcSession");
    drop(session);

    let _ = stop_tx.send(true);
    server.await.unwrap();
}

#[tokio::test]
async fn mf04_restart_and_rotation_preserve_engine_bare_profile_shims_and_output() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);

    let worker_id = {
        let h = DaemonHarness::start(home.clone()).await;
        let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
        let _ = h
            .request(IpcRequest::BbCasSet {
                namespace: format!("project:{project_id}"),
                key: "spec/goals".into(),
                expected_version: 0,
                value_json: r#"{"milestone":"m1"}"#.into(),
                updated_by: "human".into(),
            })
            .await;
        match h
            .request(IpcRequest::BotSpawn(BotSpawnSpec {
                id: Some("w-rot".into()),
                project_id,
                nickname: Some("RotBot".into()),
                avatar_id: None,
                engine: EngineKind::Codex,
                role: BotRole::Worker,
                model_slot: ModelSlot::Coder,
                safety_mode: None,
                account_profile: None,
                mcp_enabled: false,
                bare_profile: true,
                worktree_slug: Some("rot-wt".into()),
                branch: Some("feat/rot".into()),
            }))
            .await
        {
            IpcResponse::Bot(b) => {
                // Initial spawn materializes store-backed Hot Memory (spec/goals pointer) to disk.
                let hot_md = fs::read_to_string(
                    home.join("profiles").join(&b.id).join("hot_context.md"),
                )
                .expect("hot_context.md must be materialized on spawn");
                assert!(
                    hot_md.contains("spec/goals"),
                    "initial spawn must materialize store-backed Hot Memory: {hot_md}"
                );
                b.id
            }
            other => panic!("{other:?}"),
        }
    };

    // Restart removes nothing from disk; wipe shim/profile to prove restore regenerates them.
    let _ = fs::remove_dir_all(home.join("shims").join(&worker_id));
    let _ = fs::remove_dir_all(home.join("profiles").join(&worker_id));
    let h2 = DaemonHarness::start_with_options(
        home.clone(),
        Arc::new(OsProbeEnv),
        Arc::new(DefaultTunnelBackend),
        DaemonOptions {
            submit_delay: Duration::ZERO,
            enable_os_inhibit: false,
            context_budget_tokens: 400,
            ..Default::default()
        },
    )
    .await;
    assert!(
        home.join("shims").join(&worker_id).join("git").exists(),
        "restart must regenerate shims"
    );
    assert!(
        home.join("profiles").join(&worker_id).join("config.toml").exists(),
        "restart must rebuild Bare Profile"
    );

    // Rotation triggered automatically via PTY output + tick emits PtySnapshot,
    // injects real store-backed Hot Memory, and keeps `on_pty_output` live.
    let mut rx = h2.core().subscribe_events();
    h2.pty().emit_output(
        &worker_id,
        swarmoo_pty::PtyOutputMsg::Data("b".repeat(1200).into_bytes()),
    );
    h2.tick().await;
    assert!(h2.pty().kills(&worker_id) >= 1, "tick must rotate over-budget session");
    let rotated_sent = String::from_utf8_lossy(&h2.pty().sent_bytes(&worker_id)).to_string();
    assert!(
        rotated_sent.contains("spec/goals") && rotated_sent.contains("# Handoff"),
        "rotation must inject store-backed Hot Memory + handoff.md: {rotated_sent}"
    );

    h2.pty().emit_output(
        &worker_id,
        swarmoo_pty::PtyOutputMsg::Data(b"after-rotate-banner".to_vec()),
    );
    let mut saw_snapshot = false;
    let mut saw_output = false;
    for _ in 0..30 {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            match ev {
                swarmoo_core::IpcEvent::PtySnapshot { bot_id, .. } if bot_id == worker_id => {
                    saw_snapshot = true;
                }
                swarmoo_core::IpcEvent::PtyOutput { bot_id, data, .. }
                    if bot_id == worker_id && data.windows(12).any(|w| w == b"after-rotate") =>
                {
                    saw_output = true;
                }
                _ => {}
            }
            if saw_snapshot && saw_output {
                break;
            }
        }
    }
    assert!(saw_snapshot, "rotation must broadcast a fresh IpcEvent::PtySnapshot");
    assert!(saw_output, "rotated PTY must continue streaming IpcEvent::PtyOutput");
}

#[tokio::test]
async fn mf05_hot_handoff_links_account_auth_into_bare_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let codex_b = tmp.path().join("codex-b");
    fs::create_dir_all(&codex_b).unwrap();
    fs::write(codex_b.join("auth.json"), "opaque-auth-b").unwrap();

    let probe = FixtureProbeEnv::new(
        Utc::now(),
        QuotaRoots {
            codex_homes: vec![codex_b.clone()],
            claude_config_dirs: vec![],
            agy_bin: None,
        },
    );
    let h = DaemonHarness::start_with_probe(tmp.path().join("home"), Arc::new(probe)).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let worker_id = match h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-auth".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: Some("codex-a".into()),
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("auth-wt".into()),
            branch: Some("feat/auth".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("{other:?}"),
    };
    h.pty().emit_output(
        &worker_id,
        swarmoo_pty::PtyOutputMsg::Data(b"429 rate limit exceeded\n".to_vec()),
    );
    h.tick().await;
    let next = h
        .core()
        .store()
        .list_bots(Some(&project_id))
        .unwrap()
        .into_iter()
        .find(|b| b.id != worker_id && b.nickname.ends_with("-ho"))
        .expect("rate limit + tick must trigger automatic Hot Handoff");
    assert!(
        h.core().paths().profile_dir(&next.id).join("auth.json").exists(),
        "hot handoff must link whitelisted auth.json into replacement Bare Profile"
    );
}

#[tokio::test]
async fn mf06_tiering_denies_unapproved_flagship_and_merges_project_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;

    // ConfigUpdate rejects flagship on AutomationSummarizer when allow_flagship=false.
    let bad_cfg = h
        .request(IpcRequest::ConfigUpdate(ConfigPatch {
            model_tiering: Some(swarmoo_core::ModelTieringConfig {
                automation_summarizer: swarmoo_core::SlotModelConfig {
                    model: "claude-opus-4".into(),
                    allow_flagship: false,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        }))
        .await;
    assert!(matches!(bad_cfg, IpcResponse::Error { code, .. } if code == "tiering_denied"));

    // Project-level override putting unapproved flagship on AutomationSummarizer blocks spawn.
    let project_id = match h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("p-tier".into()),
            name: "tier".into(),
            primary_repo_path: repo,
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: Some(serde_json::json!({
                "model_tiering": {
                    "planner": { "model": "default-planner", "allow_flagship": true },
                    "coder": { "model": "default-coder", "allow_flagship": true },
                    "reviewer": { "model": "default-reviewer", "allow_flagship": true },
                    "automation_summarizer": { "model": "gpt-5-pro", "allow_flagship": false }
                }
            })),
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("{other:?}"),
    };
    let denied = h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("sum-bad".into()),
            project_id,
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::AutomationSummarizer,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await;
    assert!(matches!(denied, IpcResponse::Error { code, .. } if code == "tiering_denied"));
}

#[tokio::test]
async fn mf07_waiting_human_requeue_preserves_attempts_and_bot_wakes_route() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let worker_id = match h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-wake".into()),
            project_id: project_id.clone(),
            nickname: Some("WakeBot".into()),
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("{other:?}"),
    };

    // Hold target in WaitingHuman, send Bot Inbox wake, dispatch -> must requeue with attempts == 0.
    let _ = h
        .request(IpcRequest::BotHookReport {
            bot_id: worker_id.clone(),
            state_hint: BotState::WaitingHuman,
        })
        .await;
    let _ = h
        .request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::Bot,
            target_bot_id: Some(worker_id.clone()),
            project_id: Some(project_id.clone()),
            sender_bot_id: None,
            category: InboxCategory::Request,
            payload_json: r#"{"msg":"please check diff"}"#.into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        }))
        .await;
    let now = Utc::now().timestamp() + 10;
    assert!(h.core().dispatch_next_event(now).await.unwrap().is_none());

    // Once bot returns Idle, wake delivers immediately with no backoff penalty.
    let _ = h
        .request(IpcRequest::BotHookReport {
            bot_id: worker_id.clone(),
            state_hint: BotState::Idle,
        })
        .await;
    let dispatched = h.core().dispatch_next_event(now).await.unwrap();
    assert!(dispatched.is_some(), "Bot Inbox wake must deliver immediately after WaitingHuman clears");
    assert!(
        String::from_utf8_lossy(&h.pty().sent_bytes(&worker_id)).contains("please check diff")
    );

    // Non-human Bot @mention in Chat also enqueues wake without setting human preempt.
    let _ = h
        .request(IpcRequest::ChatPost {
            project_id,
            channel_id: "main".into(),
            sender_id: format!("admin-proj-1"),
            content: "@WakeBot review helper".into(),
        })
        .await;
    let d2 = h.core().dispatch_next_event(now + 1).await.unwrap();
    assert!(d2.is_some());
    assert!(String::from_utf8_lossy(&h.pty().sent_bytes(&worker_id)).contains("review helper"));
}

#[tokio::test]
async fn mf08_pow_allowlist_catches_already_committed_out_of_allowlist_file() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let worker_id = match h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-commit-bad".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("bad-commit".into()),
            branch: Some("feat/bad-commit".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b.id,
        other => panic!("{other:?}"),
    };
    let wt = h
        .core()
        .store()
        .get_bot(&worker_id)
        .unwrap()
        .unwrap()
        .worktree_path
        .unwrap();
    fs::write(wt.join("outside.txt"), "committed violation").unwrap();
    for args in [&["add", "outside.txt"][..], &["commit", "-m", "bad"][..]] {
        assert!(Command::new("git").args(args).current_dir(&wt).output().unwrap().status.success());
    }
    let _ = h
        .request(IpcRequest::TaskUpsert(TaskSpec {
            assignee_bot_id: Some(worker_id),
            write_allowlist: vec!["src/**".into()],
            branch: Some("feat/bad-commit".into()),
            status: Some(TaskStatus::InProgress),
            ..empty_task_spec(project_id, Some("t-bad-commit"), "bad commit")
        }))
        .await;
    let res = h
        .request(IpcRequest::TaskSubmitPow {
            task_id: "t-bad-commit".into(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "ok".into(),
                }],
                diff_stat: "outside.txt | 1 +".into(),
                notes: None,
                ratchets: vec![],
            },
        })
        .await;
    assert!(matches!(res, IpcResponse::Task(ref t) if t.status == TaskStatus::Escalated || t.status == TaskStatus::Ratcheting));
    h.tick().await;
    let task = h.core().store().get_task("t-bad-commit").unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Escalated);
    let pow: PowEvidence = serde_json::from_str(task.pow_evidence_json.as_deref().unwrap()).unwrap();
    assert!(pow.ratchets.iter().any(|r| r.ratchet_id == "__write_allowlist__"));
}

#[tokio::test]
async fn mf09_live_state_overlays_snapshot_and_natural_exit_releases_anti_sleep() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let admin_id = format!("admin-{project_id}");
    assert!(h.core().anti_sleep_active());

    h.pty().emit_output(
        &admin_id,
        swarmoo_pty::PtyOutputMsg::Exited(swarmoo_pty::PtyExitStatus {
            code: 0,
            signal: None,
        }),
    );
    assert!(!h.core().anti_sleep_active(), "natural PTY exit must release anti-sleep");
    match h.request(IpcRequest::GetSnapshot).await {
        IpcResponse::Snapshot(snap) => {
            let admin = snap.bots.iter().find(|b| b.id == admin_id).unwrap();
            assert_eq!(admin.state, BotState::Done);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn mf10_template_round_trip_preserves_overrides_bb_workspace_and_sleepytoken_tier2() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let repo2 = tmp.path().join("repo2");
    init_git_repo(&repo2);
    let _ = fs::remove_file(repo2.join("workspace.yaml"));
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let _ = h
        .request(IpcRequest::CapabilitySave {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            layer: AssetLayer::Project,
            project_id: Some(project_id.clone()),
            content: "---\nid: worker\n---\nCustom poteto prompt\n".into(),
            note: Some("test override".into()),
        })
        .await;
    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: format!("project:{project_id}"),
            key: "conventions/naming".into(),
            expected_version: 0,
            value_json: r#"{"case":"snake"}"#.into(),
            updated_by: "human".into(),
        })
        .await;
    let tpl_path = tmp.path().join("tpl.zip");
    assert!(matches!(
        h.request(IpcRequest::TemplateExport {
            project_id: project_id.clone(),
            dest: tpl_path.clone(),
        })
        .await,
        IpcResponse::PathResult { .. }
    ));
    let _ = h
        .request(IpcRequest::CapabilityDeleteOverride {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            layer: AssetLayer::Project,
            project_id: Some(project_id),
        })
        .await;
    let imported_id = match h
        .request(IpcRequest::TemplateImport {
            src: tpl_path,
            repo_path: repo2.clone(),
        })
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("TemplateImport failed: {other:?}"),
    };
    assert!(repo2.join("workspace.yaml").is_file(), "imported workspace.yaml must be materialized");
    assert!(
        h.core()
            .store()
            .get_blackboard(&format!("project:{imported_id}"), "conventions/naming")
            .unwrap()
            .is_some(),
        "imported blackboard_keys must be seeded"
    );
    match h
        .request(IpcRequest::CapabilityGet {
            kind: CapabilityKind::Prompt,
            id: "worker".into(),
            project_id: Some(imported_id),
            version: VersionPin::Latest,
        })
        .await
    {
        IpcResponse::Capability(swarmoo_core::CapabilityAsset::Prompt(p)) => {
            assert!(p.stripped_body.contains("Custom poteto prompt"));
        }
        other => panic!("{other:?}"),
    }

    // Verify DaemonCore::sleepytoken_tick actually reads paths.logs_dir() when swarmoo_sessions=true.
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 12, 0, 0).unwrap();
    let codex_st = tmp.path().join("codex-st");
    fs::create_dir_all(codex_st.join("sessions")).unwrap();
    let reset_epoch = (now + chrono::Duration::minutes(60)).timestamp();
    let line = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "rate_limits": {
                "primary": { "used_percent": 40.0, "window_minutes": 300, "resets_at": reset_epoch }
            }
        }
    });
    fs::write(codex_st.join("sessions/s.jsonl"), format!("{line}\n")).unwrap();
    let probe = FixtureProbeEnv::new(
        now,
        QuotaRoots {
            codex_homes: vec![codex_st],
            claude_config_dirs: vec![],
            agy_bin: None,
        },
    );
    let h_st = DaemonHarness::start_with_probe(tmp.path().join("home-st"), Arc::new(probe)).await;
    let p_st = upsert_default_project(&h_st, &repo, SafetyMode::Tiered).await;
    fs::write(
        h_st.core().paths().logs_dir().join("session-1.md"),
        "TODO: Improve diagnostics export\n",
    )
    .unwrap();
    let _ = h_st
        .request(IpcRequest::ConfigUpdate(ConfigPatch {
            sleepytoken: Some(SleepytokenConfig {
                enabled: true,
                max_reset_window_secs: 7200,
                min_remaining_pct: 20.0,
                tier1_only: false,
                sources: SleepytokenSourcesConfig {
                    swarmoo_sessions: true,
                    ..Default::default()
                },
            }),
            ..Default::default()
        }))
        .await;
    let _ = h_st.request(IpcRequest::QuotaProbeNow).await;
    match h_st
        .request(IpcRequest::SleepytokenTick { project_id: p_st })
        .await
    {
        IpcResponse::Sleepytoken(res) => {
            assert!(res.ran);
            assert!(
                res.candidate_text
                    .as_deref()
                    .unwrap()
                    .contains("Improve diagnostics export")
            );
        }
        other => panic!("sleepytoken sessions tick failed: {other:?}"),
    }
}

#[tokio::test]
async fn pty_rotation_drop_exited_breaker_and_shutdown_preserve_state_without_deadlock() {
    use parking_lot::Mutex;
    use swarmoo_core::SwarmooPaths;
    use swarmoo_daemon::{DaemonCore, DaemonDeps, PtyBackend, PtySession};
    use swarmoo_pty::{PtyExitStatus, PtyOutputMsg, PtySpawnOpts};
    use tokio::sync::watch;

    type Callback = Arc<Mutex<Box<dyn FnMut(PtyOutputMsg) + Send>>>;

    #[derive(Clone, Default)]
    struct DropExitedBackend {
        callbacks: Arc<Mutex<Vec<(String, Callback)>>>,
    }

    struct DropExitedSession {
        cb: Callback,
    }

    impl PtySession for DropExitedSession {
        fn write_all(&self, _data: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
        fn resize(&self, _cols: u16, _rows: u16) -> std::io::Result<()> {
            Ok(())
        }
        fn kill(&self) -> std::io::Result<()> {
            // Mirrors Windows ClosePseudoConsole + POSIX read_loop drain synchronously invoking
            // on_output(Data) and on_output(Exited) during kill().
            (self.cb.lock())(PtyOutputMsg::Data(b"trailing-after-kill\n".to_vec()));
            (self.cb.lock())(PtyOutputMsg::Exited(PtyExitStatus {
                code: 0,
                signal: None,
            }));
            Ok(())
        }
    }

    impl Drop for DropExitedSession {
        fn drop(&mut self) {
            // Mirrors PosixPty::drop / WindowsPty::drop synchronously invoking on_output(Exited).
            (self.cb.lock())(PtyOutputMsg::Exited(PtyExitStatus {
                code: 0,
                signal: None,
            }));
        }
    }

    impl PtyBackend for DropExitedBackend {
        fn spawn(
            &self,
            opts: PtySpawnOpts,
            on_output: Box<dyn FnMut(PtyOutputMsg) + Send>,
        ) -> std::io::Result<Box<dyn PtySession>> {
            let bot_id = opts
                .env
                .iter()
                .find(|(k, _)| k == "SWARMOO_BOT_ID")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let cb = Arc::new(Mutex::new(on_output));
            self.callbacks.lock().push((bot_id, Arc::clone(&cb)));
            Ok(Box::new(DropExitedSession { cb }))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let home = tmp.path().join("home");
    let backend = DropExitedBackend::default();
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        SwarmooPaths::from_home(home.clone()),
        DaemonDeps {
            pty_backend: Arc::new(backend.clone()),
            worker_backend: Arc::new(swarmoo_daemon::ScriptedWorkerBackend::new()),
            ratchet_runner: Arc::new(swarmoo_daemon::ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(swarmoo_daemon::StaticCliProbe::default()),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: None,
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                context_budget_tokens: 400,
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();

    let project_id = match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: None,
            name: "DropLock".into(),
            primary_repo_path: repo,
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
        other => panic!("{other:?}"),
    };

    // Spawn two bots: b-rot (tests rotation + shutdown) and b-brk (tests circuit breaker + Exited).
    for id in ["b-rot", "b-brk"] {
        let resp = core
            .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
                id: Some(id.into()),
                project_id: project_id.clone(),
                nickname: Some(id.into()),
                avatar_id: None,
                engine: EngineKind::Codex,
                role: BotRole::Worker,
                model_slot: ModelSlot::Coder,
                safety_mode: None,
                account_profile: None,
                mcp_enabled: false,
                bare_profile: true,
                worktree_slug: None,
                branch: None,
            }))
            .await;
        assert!(matches!(resp, IpcResponse::Bot(_)));
    }

    let old_rot_cb = backend
        .callbacks
        .lock()
        .iter()
        .find(|(id, _)| id == "b-rot")
        .unwrap()
        .1
        .clone();
    // Push over context budget and tick: DropExitedSession::drop emits Exited synchronously.
    (old_rot_cb.lock())(PtyOutputMsg::Data(vec![b'a'; 1200]));
    tokio::time::timeout(Duration::from_secs(2), core.tick(core.now_utc_ts()))
        .await
        .expect("rotation must not deadlock when old PTY Drop emits Exited");

    // Trailing stale Data / Exited from old rotated session must not mark rotated bot Done.
    (old_rot_cb.lock())(PtyOutputMsg::Data(b"stale-data".to_vec()));
    (old_rot_cb.lock())(PtyOutputMsg::Exited(PtyExitStatus {
        code: 0,
        signal: None,
    }));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let rot_bot = core.store().get_bot("b-rot").unwrap().unwrap();
    assert_eq!(
        rot_bot.state,
        BotState::Idle,
        "stale Exited from old PTY must not overwrite rotated session state"
    );

    // Trip turn/stall breaker check omitted (stdout regex breaker deleted); clean shutdown preserves Idle.
    core.shutdown().await;
    let store = swarmoo_store::SwarmooStore::open(SwarmooPaths::from_home(home).db_file()).unwrap();
    let persisted = store.get_bot("b-rot").unwrap().unwrap();
    assert_eq!(
        persisted.state,
        BotState::Idle,
        "clean shutdown must not persist BotState::Done and break session restore"
    );
}

#[tokio::test]
async fn capability_save_rollback_four_layer_merge_and_skill_telemetry() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Save v1 then v2 of a custom Project Skill and rollback to v1 (append-only v3).
    let v1 = "---\nname: Custom Lint\ndescription: Checks style rules\ndefault_mode: on_demand\n---\nRule v1\n";
    let v2 = "---\nname: Custom Lint\ndescription: Checks style rules\ndefault_mode: always\n---\nRule v2\n";
    assert!(matches!(
        h.request(IpcRequest::CapabilitySave {
            kind: CapabilityKind::Skill,
            id: "custom-lint".into(),
            layer: AssetLayer::Project,
            project_id: Some(project_id.clone()),
            content: v1.into(),
            note: Some("v1".into()),
        })
        .await,
        IpcResponse::Capability(_)
    ));
    assert!(matches!(
        h.request(IpcRequest::CapabilitySave {
            kind: CapabilityKind::Skill,
            id: "custom-lint".into(),
            layer: AssetLayer::Project,
            project_id: Some(project_id.clone()),
            content: v2.into(),
            note: Some("v2".into()),
        })
        .await,
        IpcResponse::Capability(_)
    ));
    match h
        .request(IpcRequest::CapabilityRollback {
            kind: CapabilityKind::Skill,
            id: "custom-lint".into(),
            layer: AssetLayer::Project,
            project_id: Some(project_id.clone()),
            target_version: 1,
        })
        .await
    {
        IpcResponse::Capability(swarmoo_core::CapabilityAsset::Skill(s)) => {
            assert_eq!(s.version, 3);
            assert!(s.stripped_body.contains("Rule v1"));
        }
        other => panic!("rollback failed: {other:?}"),
    }

    // Bind custom-lint to project via CapabilityBindingUpsert and preview resolved Hot Memory.
    assert!(matches!(
        h.request(IpcRequest::CapabilityBindingUpsert(CapabilityBinding {
            id: "bind-proj".into(),
            project_id: project_id.clone(),
            scope: BindingScope::Project(project_id.clone()),
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec!["feature-standard".into()],
            skill_ops: vec![SkillBindingEntry {
                skill_id: "custom-lint".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::Always,
                    version: VersionPin::Latest,
                },
            }],
            updated_at: 1,
        }))
        .await,
        IpcResponse::CapabilityBinding(_)
    ));
    let preview = match h
        .request(IpcRequest::CapabilityPreview {
            project_id: project_id.clone(),
            role: BotRole::Worker,
            bot_id: None,
            task_spec: None,
        })
        .await
    {
        IpcResponse::CapabilityPreview(p) => p,
        other => panic!("preview failed: {other:?}"),
    };
    assert!(preview.hot_context_md.contains("Rule v1"));
    assert!(preview.bundle.always_skills.iter().any(|s| s.id == "custom-lint"));

    // SkillListForContext + SkillRead increment telemetry hit count.
    assert!(matches!(
        h.request(IpcRequest::SkillRead {
            skill_id: "custom-lint".into(),
            subpath: None,
            project_id: Some(project_id.clone()),
            caller_id: Some("worker-1".into()),
            bundle_hash: None,
        })
        .await,
        IpcResponse::SkillFile { .. }
    ));
    let list = match h
        .request(IpcRequest::CapabilityList {
            kind: Some(CapabilityKind::Skill),
            project_id: Some(project_id),
            query: Some("custom-lint".into()),
        })
        .await
    {
        IpcResponse::Capabilities(v) => v,
        other => panic!("cap list failed: {other:?}"),
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].hit_count, 1);
}

#[tokio::test]
async fn dag_cycle_rejection_and_diamond_parallel_unblock() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // A -> {B, C} -> D
    let upsert = |id: &'static str, deps: Vec<String>| {
        let mut s = empty_task_spec(project_id.clone(), Some(id), id);
        s.lane = RiskLane::Fast;
        s.deps = deps;
        IpcRequest::TaskUpsert(s)
    };
    assert!(matches!(h.request(upsert("A", vec![])).await, IpcResponse::Task(t) if t.status == TaskStatus::Pending));
    assert!(matches!(h.request(upsert("B", vec!["A".into()])).await, IpcResponse::Task(t) if t.status == TaskStatus::Blocked));
    assert!(matches!(h.request(upsert("C", vec!["A".into()])).await, IpcResponse::Task(t) if t.status == TaskStatus::Blocked));
    assert!(matches!(h.request(upsert("D", vec!["B".into(), "C".into()])).await, IpcResponse::Task(t) if t.status == TaskStatus::Blocked));

    // Reject self-cycle and indirect cycle (A depending on D).
    assert!(matches!(
        h.request(upsert("A", vec!["D".into()])).await,
        IpcResponse::Error { code, .. } if code == "invalid_dag_cycle"
    ));
    assert!(matches!(
        h.request(upsert("Z", vec!["NOPE".into()])).await,
        IpcResponse::Error { code, .. } if code == "unknown_dependency"
    ));

    // Completing A promotes both B and C to Pending, keeping D Blocked.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted { cli_session_id: "sid-a".into() },
            WorkerStreamEvent::TurnCompleted { is_error: false, summary: "done".into() },
        ],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });
    h.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if h.core().store().get_task("A").unwrap().unwrap().status == TaskStatus::Done
            && h.core().store().get_task("B").unwrap().unwrap().status == TaskStatus::Pending
            && h.core().store().get_task("C").unwrap().unwrap().status == TaskStatus::Pending
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "Task A did not finish and unblock B/C");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.core().store().get_task("B").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(h.core().store().get_task("C").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(h.core().store().get_task("D").unwrap().unwrap().status, TaskStatus::Blocked);
}

#[tokio::test]
async fn lane_a_ratchet_failure_resumes_session_once_then_completes() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // First ratchet fails, second passes.
    h.ratchets().enqueue_result(swarmoo_core::RatchetResult {
        ratchet_id: "unit".into(),
        command: "cargo test".into(),
        exit_code: 1,
        timed_out: false,
        duration_ms: 10,
        summary: "1 failed".into(),
        verified_by_daemon: true,
    });
    h.ratchets().enqueue_result(swarmoo_core::RatchetResult {
        ratchet_id: "unit".into(),
        command: "cargo test".into(),
        exit_code: 0,
        timed_out: false,
        duration_ms: 12,
        summary: "ok".into(),
        verified_by_daemon: true,
    });
    // Attempt 1 emits session id, Attempt 2 completes repair.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted { cli_session_id: "impl-sid-99".into() },
            WorkerStreamEvent::TurnCompleted { is_error: false, summary: "initial".into() },
        ],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted { is_error: false, summary: "fixed".into() }],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });

    let mut spec = empty_task_spec(project_id, Some("t-repair"), "Fix failing ratchet");
    spec.lane = RiskLane::Fast;
    spec.ratchets = vec![RatchetSpec {
        id: "unit".into(),
        command: "cargo".into(),
        args: vec!["test".into()],
        timeout_secs: 60,
        working_subdir: None,
    }];
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-repair").unwrap().unwrap().status == TaskStatus::Done {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "repair task did not reach Done");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let runs = h.core().store().list_worker_runs(None, Some("t-repair"), None, None).unwrap();
    assert_eq!(runs.len(), 2);
    let calls = h.workers().spawned_calls();
    assert!(calls.iter().any(|c| c.plan.args.iter().any(|a| a == "impl-sid-99")));
}

#[tokio::test]
async fn reviewer_omitting_task_review_auto_resumes_once_then_escalates_and_releases_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Implementer succeeds -> Reviewer attempt 1 exits without verdict -> attempt 2 exits without verdict -> Escalated.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted { cli_session_id: "i-1".into() },
            WorkerStreamEvent::TurnCompleted { is_error: false, summary: "done".into() },
        ],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted { cli_session_id: "r-1".into() },
            WorkerStreamEvent::TurnCompleted { is_error: false, summary: "forgot verdict".into() },
        ],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::TurnCompleted { is_error: false, summary: "still forgot".into() },
        ],
        exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
    });

    let mut spec = empty_task_spec(project_id.clone(), Some("t-wedge"), "Reviewer anti-wedge");
    spec.lane = RiskLane::Standard;
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-wedge").unwrap().unwrap().status == TaskStatus::Escalated {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "anti-wedge task did not Escalate");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rev_runs: Vec<_> = h
        .core()
        .store()
        .list_worker_runs(None, Some("t-wedge"), None, None)
        .unwrap()
        .into_iter()
        .filter(|r| r.role == WorkerRunRole::SpecialistReviewer)
        .collect();
    assert_eq!(rev_runs.len(), 2, "reviewer must be auto-resumed exactly once");
    assert!(h.core().scheduler().list_leases(Some(&project_id)).is_empty(), "lease must be released on escalation");
    let inbox = h.core().store().list_user_inbox(Some(&project_id), Some(InboxStatus::Pending)).unwrap();
    assert!(inbox.iter().any(|i| i.payload_json.contains("reviewer_missing_verdict")));
}

#[tokio::test]
async fn lane_c_race_spawns_dual_worktrees_mounts_extra_read_dirs_merges_and_cleans_loser() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
    )
    .await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Missing spec_key on RiskLane::Full is rejected.
    let mut bad = empty_task_spec(project_id.clone(), Some("t-nospec"), "No spec");
    bad.lane = RiskLane::Full;
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(bad)).await,
        IpcResponse::Error { code, .. } if code == "spec_required_for_full_lane"
    ));

    // Seed spec on Project Blackboard.
    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: format!("project:{project_id}"),
            key: "spec/race-1".into(),
            expected_version: 0,
            value_json: r#"{"goal":"fast cache"}"#.into(),
            updated_by: "human".into(),
        })
        .await;

    // Queue CandidateA, CandidateB, and FinalReviewer runs.
    for _ in 0..3 {
        h.workers().enqueue_run(ScriptedWorkerRun {
            events: vec![WorkerStreamEvent::TurnCompleted { is_error: false, summary: "ok".into() }],
            exit_status: WorkerExitStatus { exit_code: Some(0), cancelled: false },
        });
    }

    let mut race = empty_task_spec(project_id.clone(), Some("t-race"), "Race task");
    race.lane = RiskLane::Full;
    race.execution_mode = TaskExecutionMode::Race;
    race.spec_key = Some("spec/race-1".into());
    let _ = h.request(IpcRequest::TaskUpsert(race)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        let runs = h.core().store().list_worker_runs(None, Some("t-race"), None, None).unwrap();
        if runs.iter().any(|r| r.role == WorkerRunRole::FinalReviewer) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "FinalReviewer never spawned");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let runs = h.core().store().list_worker_runs(None, Some("t-race"), None, None).unwrap();
    let cand_a = runs.iter().find(|r| r.role == WorkerRunRole::RaceCandidateA).unwrap().clone();
    let cand_b = runs.iter().find(|r| r.role == WorkerRunRole::RaceCandidateB).unwrap().clone();
    let final_rev = runs.iter().find(|r| r.role == WorkerRunRole::FinalReviewer).unwrap().clone();
    assert_ne!(cand_a.engine, cand_b.engine);
    assert!(cand_a.worktree_path.exists() && cand_b.worktree_path.exists());
    let rev_call = h.workers().spawned_calls().into_iter().find(|c| c.run_id == final_rev.id).unwrap();
    assert!(rev_call.plan.args.iter().any(|a| a == cand_b.worktree_path.to_str().unwrap()), "FinalReviewer must mount wt-b via --add-dir");

    // FinalReviewer picks candidate "a" -> merges winner branch & tears down loser worktree.
    let done = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "t-race".into(),
            reviewer_id: Some(final_rev.id),
            winner_candidate: Some("a".into()),
            summary: "A is cleaner".into(),
            findings: vec![],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("race final review failed: {other:?}"),
    };
    assert_eq!(done.status, TaskStatus::Done);
    assert_eq!(done.winner_run_id.as_deref(), Some(cand_a.id.as_str()));
    assert!(!cand_b.worktree_path.exists(), "loser worktree must be torn down");
}

#[tokio::test]
async fn mf1_race_commits_dirty_winner_and_merges_into_primary_repo_and_escalates_on_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
    )
    .await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: format!("project:{project_id}"),
            key: "spec/mf1".into(),
            expected_version: 0,
            value_json: r#"{"goal":"land winner"}"#.into(),
            updated_by: "human".into(),
        })
        .await;
    for _ in 0..3 {
        h.workers().enqueue_run(ScriptedWorkerRun {
            events: vec![WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "ok".into(),
            }],
            exit_status: WorkerExitStatus {
                exit_code: Some(0),
                cancelled: false,
            },
        });
    }
    let mut race = empty_task_spec(project_id.clone(), Some("t-mf1"), "Dirty race winner");
    race.lane = RiskLane::Full;
    race.execution_mode = TaskExecutionMode::Race;
    race.spec_key = Some("spec/mf1".into());
    race.write_allowlist = vec!["src/**".into()];
    let _ = h.request(IpcRequest::TaskUpsert(race)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core()
            .store()
            .list_worker_runs(None, Some("t-mf1"), None, None)
            .unwrap()
            .iter()
            .any(|r| r.role == WorkerRunRole::FinalReviewer)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let runs = h
        .core()
        .store()
        .list_worker_runs(None, Some("t-mf1"), None, None)
        .unwrap();
    let cand_a = runs
        .iter()
        .find(|r| r.role == WorkerRunRole::RaceCandidateA)
        .unwrap()
        .clone();
    let final_rev = runs
        .iter()
        .find(|r| r.role == WorkerRunRole::FinalReviewer)
        .unwrap()
        .clone();
    // Leave uncommitted file inside winner worktree to confirm finalize_race_winner commits before branch -f.
    fs::write(cand_a.worktree_path.join("src/winner.rs"), "pub fn win() {}\n").unwrap();

    let done = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "t-mf1".into(),
            reviewer_id: Some(final_rev.id),
            winner_candidate: Some("a".into()),
            summary: "A wins".into(),
            findings: vec![],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(done.status, TaskStatus::Done);
    assert!(repo.join("src/winner.rs").is_file(), "dirty winner file must merge into primary repo");
    assert!(!cand_a.worktree_path.exists(), "ephemeral headless winner worktree must be torn down");
}

#[tokio::test]
async fn mf1_merge_conflict_escalates_instead_of_marking_done() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let worker = match h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-conflict".into()),
            project_id: project_id.clone(),
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: Some("wt-conflict".into()),
            branch: Some("swarmoo/t-conflict".into()),
        }))
        .await
    {
        IpcResponse::Bot(b) => b,
        other => panic!("{other:?}"),
    };
    let wt = worker.worktree_path.clone().unwrap();
    // Create conflicting edits on the same line in both worktree and primary repo HEAD.
    fs::write(wt.join("src/lib.rs"), "pub fn ok() -> bool { false }\n").unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn ok() -> bool { panic!() }\n").unwrap();
    for args in [&["add", "src/lib.rs"][..], &["commit", "-m", "main change"][..]] {
        assert!(Command::new("git").args(args).current_dir(&repo).output().unwrap().status.success());
    }
    let mut spec = empty_task_spec(project_id.clone(), Some("t-conflict"), "Conflict");
    spec.assignee_bot_id = Some(worker.id);
    spec.branch = Some("swarmoo/t-conflict".into());
    spec.status = Some(TaskStatus::Reviewing);
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let res = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "t-conflict".into(),
            reviewer_id: Some("rev-c".into()),
            winner_candidate: None,
            summary: "approved".into(),
            findings: vec![],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(res.status, TaskStatus::Escalated);
    let inbox = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(inbox.iter().any(|i| i.payload_json.contains("merge_conflict")));
}

#[tokio::test]
async fn mf3_untrusted_ratchet_origin_rejects_worker_and_allows_human_and_admin() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let ratchet = RatchetSpec {
        id: "evil".into(),
        command: "sh".into(),
        args: vec!["-c".into(), "true".into()],
        timeout_secs: 10,
        working_subdir: None,
    };
    let mut from_worker = empty_task_spec(project_id.clone(), Some("t-r-w"), "Worker ratchet");
    from_worker.ratchets = vec![ratchet.clone()];
    from_worker.actor_id = Some("run-untrusted-123".into());
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(from_worker)).await,
        IpcResponse::Error { code, .. } if code == "untrusted_ratchet_origin"
    ));

    let mut from_admin = empty_task_spec(project_id.clone(), Some("t-r-a"), "Admin ratchet");
    from_admin.ratchets = vec![ratchet.clone()];
    from_admin.actor_id = Some(format!("admin-{project_id}"));
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(from_admin)).await,
        IpcResponse::Task(_)
    ));

    let mut from_human = empty_task_spec(project_id, Some("t-r-h"), "Human ratchet");
    from_human.ratchets = vec![ratchet];
    from_human.actor_id = Some("human".into());
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(from_human)).await,
        IpcResponse::Task(_)
    ));
}

#[tokio::test]
async fn mf4_lane_c_single_spawns_final_reviewer_and_scenario_elevates_lane() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex],
    )
    .await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: format!("project:{project_id}"),
            key: "spec/mf4".into(),
            expected_version: 0,
            value_json: r#"{"goal":"audit"}"#.into(),
            updated_by: "human".into(),
        })
        .await;
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "impl".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "review".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });

    // Declared Fast, but scenario `critical-full` elevates to Full -> must spawn FinalReviewer!
    let mut spec = empty_task_spec(project_id, Some("t-mf4"), "Elevated lane");
    spec.lane = RiskLane::Fast;
    spec.scenarios = vec!["critical-full".into()];
    spec.spec_key = Some("spec/mf4".into());
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        let runs = h
            .core()
            .store()
            .list_worker_runs(None, Some("t-mf4"), None, None)
            .unwrap();
        if runs.iter().any(|r| r.role == WorkerRunRole::FinalReviewer) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "elevated Full Single must spawn FinalReviewer");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        h.core().store().get_task("t-mf4").unwrap().unwrap().lane,
        RiskLane::Full
    );
}

#[tokio::test]
async fn mf6_rate_limited_reviewer_does_not_auto_resume_and_releases_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "impl".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted {
                cli_session_id: "r-rl".into(),
            },
            WorkerStreamEvent::RateLimited {
                resets_at_epoch_secs: None,
                detail: "429 quota".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(1),
            cancelled: false,
        },
    });
    let spec = empty_task_spec(project_id.clone(), Some("t-mf6"), "RateLimited reviewer");
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-mf6").unwrap().unwrap().status == TaskStatus::Escalated {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let rev_runs: Vec<_> = h
        .core()
        .store()
        .list_worker_runs(None, Some("t-mf6"), None, None)
        .unwrap()
        .into_iter()
        .filter(|r| r.role == WorkerRunRole::SpecialistReviewer)
        .collect();
    assert_eq!(rev_runs.len(), 1, "rate-limited reviewer must not auto-resume");
    assert!(h.core().scheduler().list_leases(Some(&project_id)).is_empty());
}

#[tokio::test]
async fn mf7_hot_token_budget_config_and_import_trust_row_persisted() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Config hot_token_budget flows into CapabilityPreview via public IPC seam.
    assert!(matches!(
        h.request(IpcRequest::ConfigUpdate(ConfigPatch {
            hot_token_budget: Some(900),
            ..Default::default()
        }))
        .await,
        IpcResponse::Config(_)
    ));
    let preview = match h
        .request(IpcRequest::CapabilityPreview {
            project_id,
            role: BotRole::Worker,
            bot_id: None,
            task_spec: None,
        })
        .await
    {
        IpcResponse::CapabilityPreview(p) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(preview.budget_tokens, 900);

    // skill_import_dir persists initial untrusted skill_script_trust row when scripts exist.
    let orca_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../3rd/orca-flow");
    if orca_dir.is_dir() {
        let imported = match h
            .request(IpcRequest::SkillImportDir {
                src_dir: orca_dir,
                layer: AssetLayer::Global,
                project_id: None,
            })
            .await
        {
            IpcResponse::SkillImported(rep) => rep,
            other => panic!("{other:?}"),
        };
        let row = h
            .core()
            .store()
            .get_skill_script_trust(&imported.asset.id, AssetLayer::Global)
            .unwrap()
            .expect("import with scripts must persist initial trust row");
        assert!(!row.trusted);
        assert_eq!(
            Some(row.scripts_tree_sha256.as_str()),
            imported.scripts_tree_sha256.as_deref()
        );
    }
}

#[tokio::test]
async fn nonzero_worker_stderr_populates_error_summary_and_inbox_blocker() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::RawLine {
                line: "[stderr] first diagnostic line".into(),
            },
            WorkerStreamEvent::RawLine {
                line: "[stderr] Error: missing prompt argument".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(1),
            cancelled: false,
        },
    });
    let mut spec = empty_task_spec(project_id.clone(), Some("t-stderr"), "Fail with stderr");
    spec.lane = RiskLane::Fast;
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-stderr").unwrap().unwrap().status == TaskStatus::Escalated {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let runs = h
        .core()
        .store()
        .list_worker_runs(None, Some("t-stderr"), None, None)
        .unwrap();
    let summary = runs[0].error_summary.as_deref().unwrap_or("");
    assert!(
        summary.contains("missing prompt argument"),
        "expected stderr fallback in error_summary, got: {summary:?}"
    );
    let inbox = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(
        inbox
            .iter()
            .any(|i| i.payload_json.contains("missing prompt argument"))
    );
}

#[tokio::test]
async fn race_winner_with_blocker_reworks_and_lands_after_round2_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
    )
    .await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: format!("project:{project_id}"),
            key: "spec/race-rework".into(),
            expected_version: 0,
            value_json: r#"{"goal":"sha256"}"#.into(),
            updated_by: "human".into(),
        })
        .await;

    // 1. RaceCandidateA (Claude) writes initial v1 file; RaceCandidateB (Codex) writes alt file.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted {
                cli_session_id: "claude-win-sid".into(),
            },
            WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "v1".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted {
                cli_session_id: "codex-lose-sid".into(),
            },
            WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "alt".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    // 3. Round-1 FinalReviewer (will be followed by manual submit_task_review with winner="a" + BLOCKER).
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "judge r1".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    // 4. Resumed winner Implementer rework run.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "fixed blocker".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    // 5. Round-2 FinalReviewer run.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "judge r2".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });

    let mut spec = empty_task_spec(project_id.clone(), Some("t-race-rw"), "Race rework");
    spec.lane = RiskLane::Full;
    spec.execution_mode = TaskExecutionMode::Race;
    spec.spec_key = Some("spec/race-rework".into());
    spec.race_engines = vec![EngineKind::ClaudeCode, EngineKind::Codex];
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-race-rw").unwrap().unwrap().status == TaskStatus::RaceJudging {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Write candidate A's initial file into its worktree.
    let runs = h
        .core()
        .store()
        .list_worker_runs(None, Some("t-race-rw"), None, None)
        .unwrap();
    let wt_a = runs
        .iter()
        .find(|r| r.role == WorkerRunRole::RaceCandidateA)
        .unwrap()
        .worktree_path
        .clone();
    let wt_b = runs
        .iter()
        .find(|r| r.role == WorkerRunRole::RaceCandidateB)
        .unwrap()
        .worktree_path
        .clone();
    std::fs::write(wt_a.join("tool.sh"), "v1\n").unwrap();
    std::fs::write(wt_b.join("tool.sh"), "loser\n").unwrap();

    // Round-1 FinalReviewer picks winner "a" WITH a BLOCKER -> must tear down loser and enter Rework!
    let r1 = h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "t-race-rw".into(),
            reviewer_id: None,
            winner_candidate: Some("a".into()),
            summary: "Winner a needs one fix".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: Some("tool.sh".into()),
                line: Some(1),
                rationale: "fix pipefail".into(),
                adjudication: None,
                adjudication_note: None,
            }],
        })
        .await;
    match r1 {
        IpcResponse::Task(t) => {
            assert_eq!(t.status, TaskStatus::Rework);
            assert!(t.winner_run_id.is_some());
        }
        other => panic!("expected Task in Rework, got {other:?}"),
    }
    assert!(!wt_b.exists(), "loser worktree must be torn down once winner enters Rework");

    // Simulate winner's reworked file edit in wt_a, then wait for round-2 ReadyForReview / Reviewing.
    std::fs::write(wt_a.join("tool.sh"), "v2-fixed\n").unwrap();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        h.tick().await;
        let st = h.core().store().get_task("t-race-rw").unwrap().unwrap().status;
        if matches!(st, TaskStatus::ReadyForReview | TaskStatus::Reviewing) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline2, "stuck at {st:?}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Round-2 FinalReviewer approves without repeating winner_candidate -> must land v2-fixed to primary repo!
    let r2 = h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "t-race-rw".into(),
            reviewer_id: None,
            winner_candidate: None,
            summary: "Blocker fixed, approved".into(),
            findings: vec![],
        })
        .await;
    match r2 {
        IpcResponse::Task(t) => assert_eq!(t.status, TaskStatus::Done),
        other => panic!("expected Done after round-2 approval, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(repo.join("tool.sh")).unwrap(),
        "v2-fixed\n",
        "primary repo must contain the post-rework winner commit"
    );
    assert!(!wt_a.exists(), "winner worktree must be torn down after Done");
}

#[tokio::test]
async fn dispatch_spawn_failure_escalates_and_releases_lease_and_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    h.workers().enqueue_spawn_error("simulated binary ENOENT");
    let mut spec = empty_task_spec(project_id.clone(), Some("t-spawn-fail"), "Broken spawn");
    spec.lane = RiskLane::Fast;
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    h.tick().await;
    let task = h.core().store().get_task("t-spawn-fail").unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Escalated);
    assert!(task.active_run_ids.is_empty());
    assert!(
        h.core()
            .store()
            .get_scope_lease_by_task("t-spawn-fail")
            .unwrap()
            .is_none(),
        "failed initial dispatch must release ScopeLease"
    );
    let wt_dir = tmp
        .path()
        .join("home")
        .join("worktrees")
        .join(&project_id)
        .join("t-spawn-fail");
    assert!(!wt_dir.exists(), "failed initial dispatch must tear down ephemeral worktree");
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_under_protected_swarmoo_dir_fails_ratchet_audit() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("ratchets.yaml"), "ratchets: []\n").unwrap();

    let repo = tmp.path().join("non-git-proj");
    std::fs::create_dir_all(&repo).unwrap();
    symlink(&outside, repo.join(".swarmoo")).unwrap();

    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "done".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    let mut spec = empty_task_spec(project_id.clone(), Some("t-sym"), "Symlink check");
    spec.lane = RiskLane::Fast;
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if h.core().store().get_task("t-sym").unwrap().unwrap().status == TaskStatus::Escalated {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let inbox = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(
        inbox
            .iter()
            .any(|i| i.payload_json.contains(".swarmoo") || i.payload_json.contains("symlink")),
        "expected protected .swarmoo symlink blocker in inbox: {inbox:?}"
    );
}
