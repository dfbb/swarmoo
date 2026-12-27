use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde_json::json;
use swarmoo_cli_adapter::WorkerStreamEvent;
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, BotSpawnSpec, CapabilityBinding, CapabilityKind,
    DEFAULT_HOT_TOKEN_BUDGET, EngineKind, FindingAdjudication, InboxCategory, InboxNew,
    InboxScope, InboxStatus, IpcRequest, IpcResponse, JrpgTheme, PRIORITY_ADMIN, PRIORITY_WORKER,
    PowCommandResult, PowEvidence, ProjectSpec, RatchetSpec,
    ReviewFinding, ReviewSeverity, RiskLane, SafetyMode, SkillActivationMode, SkillBindingEntry,
    SkillScriptTrust, TaskExecutionMode, TaskSpec, TaskStatus, VersionPin, WorkerRunRole,
};
use swarmoo_daemon::DaemonHarness;
use swarmoo_daemon::DaemonOptions;
use swarmoo_daemon::worker_runner::{ScriptedWorkerRun, WorkerExitStatus};
use swarmoo_memory::estimate_tokens;
use swarmoo_pty::PtyOutputMsg;
use swarmoo_quota::{FixtureProbeEnv, QuotaRoots};
use swarmoo_store::EventNew;
use swarmoo_tunnel::DefaultTunnelBackend;

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn base() -> bool { true }\n").unwrap();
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
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn task_spec(project_id: &str, id: &str, title: &str, lane: RiskLane) -> TaskSpec {
    TaskSpec {
        id: Some(id.into()),
        project_id: project_id.into(),
        swarm_id: None,
        title: title.into(),
        description: format!("Deliver {title}"),
        deps: vec![],
        lane,
        execution_mode: TaskExecutionMode::Single,
        scope: None,
        write_allowlist: vec!["src/**".into()],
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

async fn create_project(h: &DaemonHarness, id: &str, name: &str, repo: &Path, spawn_admin: bool) {
    let resp = h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some(id.into()),
            name: name.into(),
            primary_repo_path: repo.to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin,
        }))
        .await;
    assert!(matches!(resp, IpcResponse::Project(_)), "upsert failed: {resp:?}");
}

async fn spawn_bot(
    h: &DaemonHarness,
    project_id: &str,
    id: &str,
    nickname: &str,
    engine: EngineKind,
    role: BotRole,
) {
    let resp = h
        .request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some(id.into()),
            project_id: project_id.into(),
            nickname: Some(nickname.into()),
            avatar_id: None,
            engine,
            role,
            model_slot: role.default_model_slot(),
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: role.default_bare_profile(),
            worktree_slug: None,
            branch: None,
        }))
        .await;
    assert!(matches!(resp, IpcResponse::Bot(_)), "spawn failed: {resp:?}");
}

async fn wait_task_status(h: &DaemonHarness, task_id: &str, target: TaskStatus) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        if let Some(t) = h.core().store().get_task(task_id).unwrap()
            && t.status == target
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "task {task_id} did not reach {target:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn project_01_sysinfo_lane_a_dispatch_and_ratchet() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-1");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-1", "sysinfo", &repo, false).await;
    assert!(
        h.core().store().list_bots(Some("project-1")).unwrap().is_empty(),
        "project upsert must not auto-spawn Admin"
    );

    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted {
                cli_session_id: "p1-sid".into(),
            },
            WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "sysinfo complete".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    let mut spec = task_spec("project-1", "p1-t1", "CPU/mem/macOS monitor", RiskLane::Fast);
    spec.ratchets = vec![RatchetSpec {
        id: "smoke".into(),
        command: "sh".into(),
        args: vec!["-c".into(), "true".into()],
        timeout_secs: 30,
        working_subdir: None,
    }];
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(spec)).await,
        IpcResponse::Task(t) if t.status == TaskStatus::Pending
    ));
    wait_task_status(&h, "p1-t1", TaskStatus::Done).await;
    assert!(!h.ratchets().captured_requests().is_empty());

    // Tampering with .swarmoo/** is unconditionally rejected even with empty write_allowlist.
    let tamper_wt = tmp.path().join("tamper");
    init_git_repo(&tamper_wt);
    fs::create_dir_all(tamper_wt.join(".swarmoo")).unwrap();
    fs::write(tamper_wt.join(".swarmoo/ratchets.yaml"), "[]\n").unwrap();
    let verdict = swarmoo_daemon::ratchet::check_changed_paths_allowlist(
        &[".swarmoo/ratchets.yaml".to_string()],
        &[],
    );
    assert!(!verdict.protected_swarmoo_violations.is_empty());
}

#[tokio::test]
async fn project_02_battery_bot_inbox_request_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-2");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-2", "battery", &repo, true).await;
    spawn_bot(
        &h,
        "project-2",
        "p2-worker",
        "Volt",
        EngineKind::Codex,
        BotRole::Worker,
    )
    .await;

    // Enqueue low-priority worker event first, then higher-priority Admin & Human Inbox messages.
    h.core()
        .store()
        .enqueue_event(EventNew {
            dedup_key: "p2-low".into(),
            kind: "prompt".into(),
            target_bot_id: Some("p2-worker".into()),
            priority: PRIORITY_WORKER,
            payload_json: json!({"text": "low-priority-note"}).to_string(),
            created_at: 1,
        })
        .await
        .unwrap();
    let _ = h
        .request(IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::Bot,
            target_bot_id: Some("Volt".into()),
            project_id: Some("project-2".into()),
            sender_bot_id: Some("admin-project-2".into()),
            category: InboxCategory::Request,
            payload_json: r#"{"action":"battery_check"}"#.into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        }))
        .await;
    let _ = h
        .request(IpcRequest::ChatPost {
            project_id: "project-2".into(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "@Volt report charge now".into(),
        })
        .await;

    let now = Utc::now().timestamp() + 10;
    assert!(h.core().dispatch_next_event(now).await.unwrap().is_some());
    let sent = String::from_utf8_lossy(&h.pty().sent_bytes("p2-worker")).to_string();
    assert!(sent.contains("report charge now"), "human must preempt: {sent}");
    assert!(!sent.contains("low-priority-note"));

    assert!(h.core().dispatch_next_event(now + 1).await.unwrap().is_some());
    let sent2 = String::from_utf8_lossy(&h.pty().sent_bytes("p2-worker")).to_string();
    assert!(sent2.contains("battery_check"), "admin outranks worker: {sent2}");
}

#[tokio::test]
async fn project_03_dir_stats_blackboard_cas() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-3");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-3", "dirstats", &repo, false).await;

    let v1 = h
        .request(IpcRequest::BbCasSet {
            namespace: "project:project-3".into(),
            key: "stats/summary".into(),
            expected_version: 0,
            value_json: r#"{"files":12}"#.into(),
            updated_by: "worker-a".into(),
        })
        .await;
    assert!(matches!(v1, IpcResponse::BlackboardEntry(Some(e)) if e.version == 1));

    let conflict = h
        .request(IpcRequest::BbCasSet {
            namespace: "project:project-3".into(),
            key: "stats/summary".into(),
            expected_version: 0,
            value_json: r#"{"files":99}"#.into(),
            updated_by: "worker-b".into(),
        })
        .await;
    assert!(matches!(conflict, IpcResponse::CasConflict { current_version: 1, .. }));

    let v2 = h
        .request(IpcRequest::BbCasSet {
            namespace: "project:project-3".into(),
            key: "stats/summary".into(),
            expected_version: 1,
            value_json: r#"{"files":15}"#.into(),
            updated_by: "worker-b".into(),
        })
        .await;
    assert!(matches!(v2, IpcResponse::BlackboardEntry(Some(e)) if e.version == 2));
}

#[tokio::test]
async fn project_04_clipboard_chat_mentions_multi_bot() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-4");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-4", "clipboard", &repo, false).await;
    spawn_bot(
        &h,
        "project-4",
        "p4-alice",
        "Alice",
        EngineKind::ClaudeCode,
        BotRole::Worker,
    )
    .await;
    spawn_bot(
        &h,
        "project-4",
        "p4-bob",
        "Bob",
        EngineKind::Codex,
        BotRole::Worker,
    )
    .await;

    let _ = h
        .request(IpcRequest::ChatPost {
            project_id: "project-4".into(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "请 @Alice、帮我检查剪贴板去尾空格".into(),
        })
        .await;
    let now = Utc::now().timestamp() + 10;
    let _ = h.core().dispatch_next_event(now).await.unwrap();
    let _ = h.core().dispatch_next_event(now + 1).await.unwrap();

    assert!(
        String::from_utf8_lossy(&h.pty().sent_bytes("p4-alice")).contains("剪贴板去尾空格"),
        "Alice must be woken"
    );
    assert!(
        h.pty().sent_bytes("p4-bob").is_empty(),
        "unmentioned Bob must not receive CC wakeup noise"
    );
}

#[tokio::test]
async fn project_05_process_check_lane_b_dev_and_reviewer() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-5");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex],
    )
    .await;
    create_project(&h, "project-5", "proccheck", &repo, false).await;

    // Implementer succeeds; Reviewer attempt 1 forgets task_review -> auto-resumed once -> Escalated.
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![
            WorkerStreamEvent::SessionStarted {
                cli_session_id: "p5-impl".into(),
            },
            WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "implemented".into(),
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
                cli_session_id: "p5-rev".into(),
            },
            WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: "no tool call".into(),
            },
        ],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });
    h.workers().enqueue_run(ScriptedWorkerRun {
        events: vec![WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "still no verdict".into(),
        }],
        exit_status: WorkerExitStatus {
            exit_code: Some(0),
            cancelled: false,
        },
    });

    let spec = task_spec("project-5", "p5-t1", "Process checker", RiskLane::Standard);
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;
    wait_task_status(&h, "p5-t1", TaskStatus::Escalated).await;

    let runs = h
        .core()
        .store()
        .list_worker_runs(None, Some("p5-t1"), None, None)
        .unwrap();
    let impl_run = runs
        .iter()
        .find(|r| r.role == WorkerRunRole::Implementer)
        .unwrap();
    let rev_runs: Vec<_> = runs
        .iter()
        .filter(|r| r.role == WorkerRunRole::SpecialistReviewer)
        .collect();
    assert_eq!(rev_runs.len(), 2);
    assert_ne!(impl_run.engine, rev_runs[0].engine, "Lane B review must be heterogeneous");
    assert!(h.core().scheduler().list_leases(Some("project-5")).is_empty());
}

#[tokio::test]
async fn project_06_disk_alert_pty_handoff_and_event_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-6");
    init_git_repo(&repo);
    let now = Utc.with_ymd_and_hms(2026, 12, 27, 10, 0, 0).unwrap();
    let codex_a = tmp.path().join("codex-a");
    let codex_b = tmp.path().join("codex-b");
    fs::create_dir_all(&codex_a).unwrap();
    fs::create_dir_all(&codex_b).unwrap();
    let probe = FixtureProbeEnv::new(
        now,
        QuotaRoots {
            codex_homes: vec![codex_a, codex_b],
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
    create_project(&h, "project-6", "diskalert", &repo, false).await;
    spawn_bot(
        &h,
        "project-6",
        "p6-worker",
        "DiskBot",
        EngineKind::Codex,
        BotRole::Worker,
    )
    .await;

    h.pty().emit_output(
        "p6-worker",
        PtyOutputMsg::Data(b"HTTP 429 rate limit exceeded\n".to_vec()),
    );
    h.tick().await;
    let replacement = h
        .core()
        .store()
        .list_bots(Some("project-6"))
        .unwrap()
        .into_iter()
        .find(|b| b.id != "p6-worker" && b.nickname.ends_with("-ho"))
        .expect("Hot Handoff must spawn replacement bot");
    assert!(
        String::from_utf8_lossy(&h.pty().sent_bytes(&replacement.id)).contains("# Handoff")
    );
}

#[tokio::test]
async fn project_07_dedup_lines_blocker_rework_and_adjudication() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-7");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex],
    )
    .await;
    create_project(&h, "project-7", "dedup", &repo, false).await;

    // Seed spec & move task through Reviewing -> Rework -> resumed Implementer -> Adjudication Drop -> Done.
    let spec = task_spec("project-7", "p7-t1", "Dedup lines CLI", RiskLane::Standard);
    let _ = h.request(IpcRequest::TaskUpsert(spec)).await;
    let mut t = h.core().store().get_task("p7-t1").unwrap().unwrap();
    t.status = TaskStatus::Reviewing;
    h.core().store().upsert_task(t).await.unwrap();

    // Missing file/line rejected.
    let bad = h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "p7-t1".into(),
            reviewer_id: Some("rev-1".into()),
            winner_candidate: None,
            summary: "bad".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: None,
                line: None,
                rationale: "missing location".into(),
                adjudication: None,
                adjudication_note: None,
            }],
        })
        .await;
    assert!(matches!(bad, IpcResponse::Error { code, .. } if code == "invalid_blocker_finding"));

    // Round 1: 1 BLOCKER + 1 NIT -> Rework.
    let r1 = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "p7-t1".into(),
            reviewer_id: Some("rev-1".into()),
            winner_candidate: None,
            summary: "fix edge case".into(),
            findings: vec![
                ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(10),
                    rationale: "drops trailing newline".into(),
                    adjudication: None,
                    adjudication_note: None,
                },
                ReviewFinding {
                    severity: ReviewSeverity::Nit,
                    file: Some("src/lib.rs".into()),
                    line: Some(2),
                    rationale: "minor style nit".into(),
                    adjudication: None,
                    adjudication_note: None,
                },
            ],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(r1.status, TaskStatus::Rework);

    // Human Drops the blocker -> task completes directly without blocking on NIT.
    let done = match h
        .request(IpcRequest::TaskAdjudicateFinding {
            task_id: "p7-t1".into(),
            round: 1,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("acceptable behavior".into()),
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(done.status, TaskStatus::Done);
    let _ = PowEvidence {
        commands: vec![PowCommandResult {
            command: "true".into(),
            exit_code: 0,
            summary: "ok".into(),
        }],
        diff_stat: String::new(),
        notes: None,
        ratchets: vec![],
    };
}

#[tokio::test]
async fn project_08_sysinfo_markdown_dag_parallel_scope_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-8");
    init_git_repo(&repo);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-8", "sysinfo-md", &repo, false).await;

    // T1 (scope=core, src/core/**) || T2 (scope=fmt, src/fmt/**) -> T3
    let mut t1 = task_spec("project-8", "p8-t1", "Collect", RiskLane::Fast);
    t1.scope = Some("core".into());
    t1.write_allowlist = vec!["src/core/**".into()];
    let mut t2 = task_spec("project-8", "p8-t2", "Format", RiskLane::Fast);
    t2.scope = Some("fmt".into());
    t2.write_allowlist = vec!["src/fmt/**".into()];
    let mut t3 = task_spec("project-8", "p8-t3", "Assemble", RiskLane::Fast);
    t3.deps = vec!["p8-t1".into(), "p8-t2".into()];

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
    let _ = h.request(IpcRequest::TaskUpsert(t1)).await;
    let _ = h.request(IpcRequest::TaskUpsert(t2)).await;
    assert!(matches!(
        h.request(IpcRequest::TaskUpsert(t3)).await,
        IpcResponse::Task(t) if t.status == TaskStatus::Blocked
    ));

    // Verify ScopeLeaseTable directly rejects overlapping path & allows disjoint path in parallel.
    let mut table = swarmoo_daemon::ScopeLeaseTable::new();
    table
        .try_acquire("project-8", "p8-t1", "r1", "core", &["src/core/**".into()], 1)
        .unwrap();
    assert!(
        table
            .try_acquire("project-8", "p8-t2", "r2", "fmt", &["src/fmt/**".into()], 1)
            .is_ok()
    );
    assert!(
        table
            .try_acquire(
                "project-8",
                "p8-conflict",
                "r3",
                "other",
                &["src/core/mod.rs".into()],
                1
            )
            .is_err()
    );

    wait_task_status(&h, "p8-t3", TaskStatus::Done).await;
    assert_eq!(h.core().store().get_task("p8-t1").unwrap().unwrap().status, TaskStatus::Done);
    assert_eq!(h.core().store().get_task("p8-t2").unwrap().unwrap().status, TaskStatus::Done);
}

#[tokio::test]
async fn project_09_sha256_lane_c_race_and_final_review() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("project-9");
    init_git_repo(&repo);
    let h = DaemonHarness::start_with_engines(
        tmp.path().join("home"),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
    )
    .await;
    create_project(&h, "project-9", "sha256", &repo, false).await;

    let _ = h
        .request(IpcRequest::BbCasSet {
            namespace: "project:project-9".into(),
            key: "spec/sha256".into(),
            expected_version: 0,
            value_json: r#"{"algo":"sha256"}"#.into(),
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

    let mut race = task_spec("project-9", "p9-t1", "SHA-256 CLI", RiskLane::Full);
    race.execution_mode = TaskExecutionMode::Race;
    race.spec_key = Some("spec/sha256".into());
    race.race_engines = vec![EngineKind::ClaudeCode, EngineKind::Agy];
    let _ = h.request(IpcRequest::TaskUpsert(race)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        h.tick().await;
        let runs = h
            .core()
            .store()
            .list_worker_runs(None, Some("p9-t1"), None, None)
            .unwrap();
        if runs.iter().any(|r| r.role == WorkerRunRole::FinalReviewer) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "FinalReviewer did not spawn");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let runs = h
        .core()
        .store()
        .list_worker_runs(None, Some("p9-t1"), None, None)
        .unwrap();
    let cand_a = runs.iter().find(|r| r.role == WorkerRunRole::RaceCandidateA).unwrap();
    let cand_b = runs.iter().find(|r| r.role == WorkerRunRole::RaceCandidateB).unwrap();
    let final_rev = runs.iter().find(|r| r.role == WorkerRunRole::FinalReviewer).unwrap();
    assert_eq!(cand_a.engine, EngineKind::ClaudeCode);
    assert_eq!(cand_b.engine, EngineKind::Agy);
    assert_eq!(final_rev.engine, EngineKind::Codex);
    let rev_call = h
        .workers()
        .spawned_calls()
        .into_iter()
        .find(|c| c.run_id == final_rev.id)
        .unwrap();
    assert!(
        rev_call
            .plan
            .args
            .iter()
            .any(|a| a == cand_b.worktree_path.to_str().unwrap())
    );

    let done = match h
        .request(IpcRequest::TaskReviewSubmit {
            task_id: "p9-t1".into(),
            reviewer_id: Some(final_rev.id.clone()),
            winner_candidate: Some("b".into()),
            summary: "B is simpler".into(),
            findings: vec![],
        })
        .await
    {
        IpcResponse::Task(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(done.status, TaskStatus::Done);
    assert_eq!(done.winner_run_id.as_deref(), Some(cand_b.id.as_str()));
    assert!(!cand_a.worktree_path.exists());
}

#[tokio::test]
async fn project_10_cross_project_aggregation_and_capability_library() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("project-1");
    let repo_10 = tmp.path().join("project-10");
    init_git_repo(&repo_a);
    init_git_repo(&repo_10);
    let h = DaemonHarness::start(tmp.path().join("home")).await;
    create_project(&h, "project-1", "sysinfo", &repo_a, true).await;
    create_project(&h, "project-10", "aggregator", &repo_10, true).await;

    // Cross-project discovery via ProjectList + cross-project @project-1:Admin routing.
    assert!(matches!(
        h.request(IpcRequest::ProjectList).await,
        IpcResponse::Projects(p) if p.len() == 2
    ));
    let _ = h
        .request(IpcRequest::ChatPost {
            project_id: "project-10".into(),
            channel_id: "main".into(),
            sender_id: "admin-project-10".into(),
            content: "@project-1:Admin please confirm test.sh".into(),
        })
        .await;
    let now = Utc::now().timestamp() + 10;
    assert!(h.core().dispatch_next_event(now).await.unwrap().is_some());
    assert!(
        String::from_utf8_lossy(&h.pty().sent_bytes("admin-project-1"))
            .contains("confirm test.sh")
    );

    // Import real 3rd/orca-flow skill package -> scripts default Untrusted.
    let orca_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../3rd/orca-flow");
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
            other => panic!("orca-flow import failed: {other:?}"),
        };
        assert_eq!(imported.asset.script_trust, SkillScriptTrust::Untrusted);

        // Bind Global -> Project + 2 Scenarios -> Role -> Task and verify Hot Memory budget & telemetry.
        let _ = h
            .request(IpcRequest::CapabilityBindingUpsert(CapabilityBinding {
                id: "b-global".into(),
                project_id: String::new(),
                scope: BindingScope::Global,
                prompt_override: None,
                prompt_version: VersionPin::Latest,
                scenarios: vec!["bugfix-fast".into()],
                skill_ops: vec![SkillBindingEntry {
                    skill_id: imported.asset.id.clone(),
                    op: BindOp::Add {
                        mode: SkillActivationMode::OnDemand,
                        version: VersionPin::Latest,
                    },
                }],
                updated_at: 1,
            }))
            .await;
        let _ = h
            .request(IpcRequest::CapabilityBindingUpsert(CapabilityBinding {
                id: "b-proj".into(),
                project_id: "project-10".into(),
                scope: BindingScope::Project("project-10".into()),
                prompt_override: None,
                prompt_version: VersionPin::Latest,
                scenarios: vec!["feature-standard".into()],
                skill_ops: vec![],
                updated_at: 2,
            }))
            .await;
        let preview = match h
            .request(IpcRequest::CapabilityPreview {
                project_id: "project-10".into(),
                role: BotRole::Worker,
                bot_id: None,
                task_spec: None,
            })
            .await
        {
            IpcResponse::CapabilityPreview(p) => p,
            other => panic!("preview failed: {other:?}"),
        };
        assert!(
            estimate_tokens(&preview.hot_context_md) <= DEFAULT_HOT_TOKEN_BUDGET,
            "Hot Memory exceeded {} token budget",
            DEFAULT_HOT_TOKEN_BUDGET
        );
        assert!(preview.hot_context_md.contains(&imported.asset.id));

        assert!(matches!(
            h.request(IpcRequest::SkillRead {
                skill_id: imported.asset.id.clone(),
                subpath: None,
                project_id: Some("project-10".into()),
                caller_id: Some("p10-run".into()),
                bundle_hash: Some(preview.bundle.bundle_hash),
            })
            .await,
            IpcResponse::SkillFile { .. }
        ));
        let caps = match h
            .request(IpcRequest::CapabilityList {
                kind: Some(CapabilityKind::Skill),
                project_id: Some("project-10".into()),
                query: Some(imported.asset.id.clone()),
            })
            .await
        {
            IpcResponse::Capabilities(v) => v,
            other => panic!("{other:?}"),
        };
        assert_eq!(caps[0].hit_count, 1);

        // Untrusted skill script execution fails closed via RatchetExecutor -> User Inbox Approval.
        if !imported.asset.scripts.is_empty() {
            let mut gated = task_spec("project-10", "p10-gate", "Run untrusted script", RiskLane::Fast);
            gated.ratchets = vec![RatchetSpec {
                id: "ext".into(),
                command: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!(
                        "{}/skills/{}/scripts/flow.py",
                        h.core().paths().home().display(),
                        imported.asset.id
                    ),
                ],
                timeout_secs: 30,
                working_subdir: None,
            }];
            let _ = h.request(IpcRequest::TaskUpsert(gated)).await;
            let _ = h.request(IpcRequest::TaskRunRatchets { task_id: "p10-gate".into() }).await;
            assert_eq!(
                h.core().store().get_task("p10-gate").unwrap().unwrap().status,
                TaskStatus::Escalated
            );
            let approvals = h
                .core()
                .store()
                .list_user_inbox(Some("project-10"), Some(InboxStatus::Pending))
                .unwrap();
            assert!(
                approvals
                    .iter()
                    .any(|i| i.category == InboxCategory::Approval
                        && i.payload_json.contains("untrusted_skill_script"))
            );
        }
    }
}
