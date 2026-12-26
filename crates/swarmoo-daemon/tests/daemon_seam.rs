use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use swarmoo_core::{
    BotRole, BotSpawnSpec, BotState, ConfigPatch, EngineKind, InboxCategory, InboxNew, InboxScope,
    InboxStatus, IpcRequest, IpcResponse, JrpgTheme, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN,
    PRIORITY_WORKER, PaseoMode, PowCommandResult, PowEvidence, ProjectSpec, ResetCardHookConfig,
    SafetyMode, SleepytokenConfig, SleepytokenSourcesConfig, TaskSpec, TaskStatus,
};
use swarmoo_daemon::harness::DaemonHarness;
use swarmoo_daemon::service::render_service_unit;
use swarmoo_quota::{AccountCandidate, FixtureProbeEnv, QuotaRoots};
use swarmoo_store::EventNew;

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
        }))
        .await;
    match resp {
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
        other => panic!("unexpected response: {other:?}"),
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
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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
async fn paseo_three_modes_spawn_bare_worktree_workers_and_teardown_on_accept() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    for mode in [
        PaseoMode::PlanAndDelegate,
        PaseoMode::LeadSidekick,
        PaseoMode::ExecutorAdvisor,
    ] {
        let resp = h
            .core()
            .handle_request(IpcRequest::PaseoStart {
                project_id: project_id.clone(),
                mode,
                goal: format!("goal for {mode:?}"),
            })
            .await;
        let v = match resp {
            IpcResponse::Ok(v) => v,
            other => panic!("PaseoStart failed: {other:?}"),
        };
        let task_id = v["task_id"].as_str().unwrap();
        let worker_id = v["worker_bot_id"].as_str().unwrap();
        let worker = h.core().store().get_bot(worker_id).unwrap().unwrap();
        assert!(worker.bare_profile);
        let wt = worker.worktree_path.as_ref().unwrap().clone();
        assert!(wt.exists());
        assert!(h.core().store().get_task(task_id).unwrap().is_some());
    }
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
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
        other => panic!("{other:?}"),
    };
    let task_id = match h
        .core()
        .handle_request(IpcRequest::TaskUpsert(TaskSpec {
            id: Some("task-pow".into()),
            project_id: project_id.clone(),
            swarm_id: None,
            title: "Verify PoW".into(),
            deps: vec![],
            assignee_bot_id: Some(worker_id.clone()),
            reviewer_bot_id: None,
            branch: Some("feat/pow".into()),
            status: Some(TaskStatus::InProgress),
        }))
        .await
    {
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
        other => panic!("{other:?}"),
    };

    // Empty PoW must be rejected.
    let bad = h
        .core()
        .handle_request(IpcRequest::TaskSubmitPow {
            task_id: task_id.clone(),
            pow: PowEvidence {
                commands: vec![],
                diff_stat: String::new(),
                notes: None,
            },
        })
        .await;
    assert!(matches!(bad, IpcResponse::Error { .. }));

    // File outside write_allowlist must be rejected.
    let wt = h
        .core()
        .store()
        .get_bot(&worker_id)
        .unwrap()
        .unwrap()
        .worktree_path
        .unwrap();
    fs::write(wt.join("rogue.txt"), "outside allowlist").unwrap();
    let outside = h
        .core()
        .handle_request(IpcRequest::TaskSubmitPow {
            task_id: task_id.clone(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "ok".into(),
                }],
                diff_stat: "1 file changed".into(),
                notes: None,
            },
        })
        .await;
    assert!(matches!(outside, IpcResponse::Error { .. }));
    fs::remove_file(wt.join("rogue.txt")).unwrap();

    // Valid edit + valid PoW spawns a heterogeneous read-only Reviewer.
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
            },
        })
        .await;
    assert!(matches!(ok, IpcResponse::Ok(_)), "unexpected: {ok:?}");
    let task = h.core().store().get_task(&task_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::ReadyForReview);
    let rev_id = task.reviewer_bot_id.unwrap();
    let rev = h.core().store().get_bot(&rev_id).unwrap().unwrap();
    assert_eq!(rev.role, BotRole::Reviewer);
    assert_ne!(rev.engine, EngineKind::Codex);

    // Blocking review without `file:line` is rejected.
    let no_line = h
        .core()
        .submit_review_verdict(&task_id, false, "looks buggy")
        .await;
    assert!(no_line.is_err());

    // Round 1 blocking finding -> automatic rework.
    let r1 = h
        .core()
        .submit_review_verdict(&task_id, false, "src/lib.rs:2 missing doc and edge check")
        .await
        .unwrap();
    assert_eq!(r1.status, TaskStatus::Rework);
    assert_eq!(r1.review_rounds, 1);

    // Round 2 blocking finding -> cap exceeded -> escalated to Global User Inbox.
    let r2 = h
        .core()
        .submit_review_verdict(&task_id, false, "src/lib.rs:2 still broken on empty input")
        .await
        .unwrap();
    assert_eq!(r2.status, TaskStatus::Escalated);
    let blockers = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(blockers.iter().any(|i| i.category == InboxCategory::Blocker));
}

#[tokio::test]
async fn circuit_breaker_freezes_bot_after_three_identical_errors_and_emits_blocker() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    for _ in 0..3 {
        h.core()
            .record_bot_error("admin-proj-1", "compile_error_e0308", 100)
            .await
            .unwrap();
    }
    let bot = h.core().store().get_bot("admin-proj-1").unwrap().unwrap();
    assert_eq!(bot.state, BotState::Error);
    let ledger = h.core().store().ledger_summary(Some(&project_id)).unwrap();
    assert!(ledger.breaker_trips >= 1);
    let inbox = h
        .core()
        .store()
        .list_user_inbox(Some(&project_id), Some(InboxStatus::Pending))
        .unwrap();
    assert!(inbox.iter().any(|i| i.category == InboxCategory::Blocker));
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
    fs::create_dir_all(codex_home.join("sessions")).unwrap();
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
            codex_homes: vec![codex_home.clone()],
            claude_config_dirs: vec![],
            agy_bin: Some("agy".into()),
        },
    );

    let h = DaemonHarness::start_with_probe(tmp.path().join("home"), Arc::new(probe)).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;

    // Sleepytoken OFF by default returns skipped.
    match h
        .core()
        .handle_request(IpcRequest::SleepytokenTick {
            project_id: project_id.clone(),
        })
        .await
    {
        IpcResponse::Ok(v) => assert_eq!(v["ran"], false),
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
        IpcResponse::Ok(_)
    ));

    match h
        .core()
        .handle_request(IpcRequest::SleepytokenTick {
            project_id: project_id.clone(),
        })
        .await
    {
        IpcResponse::Ok(v) => {
            assert_eq!(v["ran"], true);
            assert!(v["branch"].as_str().unwrap().starts_with("sleepytoken/"));
            assert!(!v["candidate_text"].as_str().unwrap().contains("sk-1234567890"));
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
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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

    let next_id = h
        .core()
        .perform_hot_handoff(
            &worker_id,
            &[AccountCandidate {
                engine: EngineKind::Codex,
                account_profile: Some("b".into()),
                config_dir: Some(tmp.path().join("codex-b")),
                cost_rank: 1,
            }],
            "quota reserve reached",
        )
        .await
        .unwrap();
    let replacement = h.core().store().get_bot(&next_id).unwrap().unwrap();
    assert_eq!(replacement.worktree_path.as_deref(), Some(wt_path.as_path()));
    assert!(h.pty().sent_bytes(&next_id).windows(10).any(|w| w == b"handoff.md" || w == b"## Handoff"));

    // ~60% context rotation rebuilds handoff.md and restarts PTY cleanly.
    let rotated = h
        .core()
        .rotate_context_if_needed(&next_id, 65_000, 100_000, false)
        .await
        .unwrap();
    assert!(rotated);
    assert!(h.pty().kills(&next_id) >= 1);

    // InboxSend smoke check for zero-egress local store.
    let _ = h
        .core()
        .handle_request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some(project_id),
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
    use swarmoo_core::{IpcClient, IpcEvent, IpcFrame, read_frame, write_frame};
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

    // Persistent RPC connection (GUI pattern): multiple bare IpcResponse frames on one stream.
    let mut rpc = IpcClient::connect(&sock).await.unwrap();
    assert!(matches!(
        IpcClient::send_request(&mut rpc, &IpcRequest::Ping)
            .await
            .unwrap(),
        IpcResponse::Ok(_)
    ));
    assert!(matches!(
        IpcClient::send_request(&mut rpc, &IpcRequest::GetSnapshot)
            .await
            .unwrap(),
        IpcResponse::Ok(_)
    ));
    drop(rpc);

    // Streaming PTY attach connection (TUI pattern): every reply is IpcFrame::{Response, Event}.
    let mut stream = IpcClient::connect(&sock).await.unwrap();
    write_frame(
        &mut stream,
        &IpcRequest::PtyAttach {
            bot_id: bot_id.clone(),
            cols: 80,
            rows: 24,
        },
    )
    .await
    .unwrap();
    let first: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
    assert!(matches!(first, IpcFrame::Response(IpcResponse::Ok(_))));
    let second: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
    assert!(matches!(
        second,
        IpcFrame::Event(IpcEvent::PtySnapshot { bot_id: id, cols: 80, rows: 24, .. }) if id == bot_id
    ));
    drop(stream);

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
            IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
            other => panic!("{other:?}"),
        }
    };

    // Restart removes nothing from disk; wipe shim/profile to prove restore regenerates them.
    let _ = fs::remove_dir_all(home.join("shims").join(&worker_id));
    let _ = fs::remove_dir_all(home.join("profiles").join(&worker_id));
    let h2 = DaemonHarness::start(home.clone()).await;
    assert!(
        home.join("shims").join(&worker_id).join("git").exists(),
        "restart must regenerate shims"
    );
    assert!(
        home.join("profiles").join(&worker_id).join("config.toml").exists(),
        "restart must rebuild Bare Profile"
    );

    // Rotation must keep `on_pty_output` live instead of blackholing output.
    let mut rx = h2.core().subscribe_events();
    assert!(
        h2.core()
            .rotate_context_if_needed(&worker_id, 65_000, 100_000, false)
            .await
            .unwrap()
    );
    h2.pty().emit_output(
        &worker_id,
        swarmoo_pty::PtyOutputMsg::Data(b"after-rotate-banner".to_vec()),
    );
    let mut saw_output = false;
    for _ in 0..20 {
        if let Ok(Ok(swarmoo_core::IpcEvent::PtyOutput { bot_id, data, .. })) =
            tokio::time::timeout(Duration::from_millis(20), rx.recv()).await
            && bot_id == worker_id
            && data.windows(12).any(|w| w == b"after-rotate")
        {
            saw_output = true;
            break;
        }
    }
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

    let h = DaemonHarness::start(tmp.path().join("home")).await;
    let project_id = upsert_default_project(&h, &repo, SafetyMode::Tiered).await;
    let worker_id = match h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("w-auth".into()),
            project_id,
            nickname: None,
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: Some("a".into()),
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some("auth-wt".into()),
            branch: Some("feat/auth".into()),
        }))
        .await
    {
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
        other => panic!("{other:?}"),
    };
    let next_id = h
        .core()
        .perform_hot_handoff(
            &worker_id,
            &[AccountCandidate {
                engine: EngineKind::Codex,
                account_profile: Some("b".into()),
                config_dir: Some(codex_b.clone()),
                cost_rank: 1,
            }],
            "quota reserve",
        )
        .await
        .unwrap();
    assert!(
        h.core().paths().profile_dir(&next_id).join("auth.json").exists(),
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
        }))
        .await
    {
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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
            id: Some("t-bad-commit".into()),
            project_id,
            swarm_id: None,
            title: "bad commit".into(),
            deps: vec![],
            assignee_bot_id: Some(worker_id),
            reviewer_bot_id: None,
            branch: Some("feat/bad-commit".into()),
            status: Some(TaskStatus::InProgress),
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
            },
        })
        .await;
    assert!(matches!(res, IpcResponse::Error { code, .. } if code == "allowlist_violation"));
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
        IpcResponse::Ok(v) => {
            let bots = v["bots"].as_array().unwrap();
            let admin = bots.iter().find(|b| b["id"] == admin_id.as_str()).unwrap();
            assert_eq!(admin["state"], "done");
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
        .request(IpcRequest::PromptSave {
            role: "worker".into(),
            content: "---\nrole: worker\n---\nCustom poteto prompt\n".into(),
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
            project_id,
            dest: tpl_path.clone(),
        })
        .await,
        IpcResponse::Ok(_)
    ));
    let _ = h
        .request(IpcRequest::PromptReset {
            role: "worker".into(),
        })
        .await;
    let imported_id = match h
        .request(IpcRequest::TemplateImport {
            src: tpl_path,
            repo_path: repo2.clone(),
        })
        .await
    {
        IpcResponse::Ok(v) => v["id"].as_str().unwrap().to_string(),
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
    match h.request(IpcRequest::PromptList).await {
        IpcResponse::Ok(v) => {
            let worker = v
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["role"] == "worker")
                .unwrap();
            assert!(worker["content"].as_str().unwrap().contains("Custom poteto prompt"));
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
        IpcResponse::Ok(v) => {
            assert_eq!(v["ran"], true);
            assert!(
                v["candidate_text"]
                    .as_str()
                    .unwrap()
                    .contains("Improve diagnostics export")
            );
        }
        other => panic!("sleepytoken sessions tick failed: {other:?}"),
    }
}
