use std::fs;
use std::path::Path;
use std::process::Command;

use swarmoo_core::{
    IpcEvent, IpcRequest, IpcResponse, JrpgTheme, OrchestrationConfig, OrchestrationRunStatus,
    OrchestrationStartSpec, OrchestrationStrategy, OrchestrationStrategyInput, ProjectSpec,
    RiskLane, SafetyMode, SwarmBusKind, SwarmTaskSpec, WorkerRunRole,
};
use swarmoo_daemon::harness::DaemonHarness;
use swarmoo_daemon::orchestrator::auth::WorkerTokenBinding;
use tempfile::tempdir;

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) -> String {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "init"]);
    git(dir, &["rev-parse", "HEAD"])
}

async fn setup_git_project(h: &DaemonHarness, id: &str, repo: &Path) -> String {
    match h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some(id.into()),
            name: id.into(),
            primary_repo_path: repo.to_path_buf(),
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
    }
}

#[tokio::test]
async fn swarm_bus_is_isolated_monotonic_redacted_and_records_implicit_reply_ack() {
    let home = tempdir().unwrap();
    let repo_dir = tempdir().unwrap();
    let _base = init_git_repo(repo_dir.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let project_id = setup_git_project(&h, "proj-bus", repo_dir.path()).await;

    let mut ev_rx = h.core().subscribe_events();

    let run = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: project_id.clone(),
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "coordinate bus".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "t1".into(),
                title: "task 1".into(),
                description: String::new(),
                deps: vec![],
                scope: None,
                write_allowlist: vec!["src/a.rs".into()],
                lane: RiskLane::Fast,
                ratchets: vec![],
                criteria: vec![],
            }],
            config: OrchestrationConfig::default(),
        }))
        .await
    {
        IpcResponse::OrchestrationRun(detail) => detail,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(run.summary.strategy, OrchestrationStrategy::Swarm);
    assert_eq!(run.summary.status, OrchestrationRunStatus::Running);
    let run_id = run.summary.id.clone();

    // Post secret-bearing directed message as human -> redacted & requires_ack defaulted true.
    let msg1 = match h
        .request(IpcRequest::SwarmBusPost {
            run_id: run_id.clone(),
            channel: None,
            kind: SwarmBusKind::Progress,
            content: "check @w-1 token=sk-1234567890abcdefghijklmnop".into(),
            mentions: vec!["w-1".into()],
            reply_to_seq: None,
            requires_ack: None,
        })
        .await
    {
        IpcResponse::SwarmBusMessage(m) => m,
        other => panic!("expected SwarmBusMessage, got {other:?}"),
    };
    assert_eq!(msg1.seq, 1);
    assert_eq!(msg1.channel, "general");
    assert_eq!(msg1.sender_id, "human");
    assert!(msg1.requires_ack);
    assert!(!msg1.content.contains("sk-1234567890abcdefghijklmnop"));
    assert!(msg1.content.contains("[redacted]"));

    // Worker replies via envelope token -> sender_id forced to worker_run_id + implicit ack on #1.
    let tok = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-1".into(),
        role: WorkerRunRole::Implementer,
        read_only: false,
        run_id: Some(run_id.clone()),
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: None,
    });
    let msg2 = match h
        .core()
        .handle_request_with_token(
            IpcRequest::SwarmBusPost {
                run_id: run_id.clone(),
                channel: Some("general".into()),
                kind: SwarmBusKind::Progress,
                content: "ack received".into(),
                mentions: vec![],
                reply_to_seq: Some(1),
                requires_ack: Some(false),
            },
            Some(&tok),
        )
        .await
    {
        IpcResponse::SwarmBusMessage(m) => m,
        other => panic!("expected SwarmBusMessage, got {other:?}"),
    };
    assert_eq!(msg2.seq, 2);
    assert_eq!(msg2.sender_id, "w-1");
    assert_eq!(msg2.reply_to_seq, Some(1));

    // Read confirms implicit ack recorded on seq 1 and isolation from project Chat.
    let msgs = match h
        .request(IpcRequest::SwarmBusRead {
            run_id: run_id.clone(),
            channel: Some("general".into()),
            since_seq: None,
            limit: None,
            mention_target: None,
        })
        .await
    {
        IpcResponse::SwarmBusMessages(list) => list,
        other => panic!("expected SwarmBusMessages, got {other:?}"),
    };
    assert_eq!(msgs.len(), 2);
    assert!(msgs[0].acked_by.iter().any(|a| a.actor_id == "w-1"));

    // Filter by mention_target.
    let mentioned = match h
        .request(IpcRequest::SwarmBusRead {
            run_id: run_id.clone(),
            channel: None,
            since_seq: None,
            limit: None,
            mention_target: Some("w-1".into()),
        })
        .await
    {
        IpcResponse::SwarmBusMessages(list) => list,
        other => panic!("expected SwarmBusMessages, got {other:?}"),
    };
    assert_eq!(mentioned.len(), 1);
    assert_eq!(mentioned[0].seq, 1);

    // Explicit SwarmBusAck on seq 2.
    let acked = match h
        .core()
        .handle_request_with_token(
            IpcRequest::SwarmBusAck {
                run_id: run_id.clone(),
                seq: 2,
            },
            Some(&tok),
        )
        .await
    {
        IpcResponse::SwarmBusMessage(m) => m,
        other => panic!("expected SwarmBusMessage, got {other:?}"),
    };
    assert!(acked.acked_by.iter().any(|a| a.actor_id == "w-1"));

    // Human Chat must stay completely empty (zero cross-contamination).
    match h
        .request(IpcRequest::ChatList {
            project_id,
            channel_id: "general".into(),
            limit: 20,
        })
        .await
    {
        IpcResponse::ChatMessages(chat) => assert!(chat.is_empty()),
        other => panic!("expected ChatMessages, got {other:?}"),
    }

    // Confirm IpcEvent::SwarmBusMessageAdded emitted.
    let mut saw_bus_ev = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, IpcEvent::SwarmBusMessageAdded(m) if m.run_id == run_id && m.seq == 1) {
            saw_bus_ev = true;
        }
    }
    assert!(saw_bus_ev, "expected IpcEvent::SwarmBusMessageAdded");

    h.shutdown().await;
}

fn find_worker_token(call: &swarmoo_daemon::worker_runner::SpawnedWorkerCall) -> String {
    call.plan
        .env
        .iter()
        .find(|(k, _)| k == "SWARMOO_WORKER_TOKEN")
        .map(|(_, v)| v.clone())
        .expect("worker must receive SWARMOO_WORKER_TOKEN")
}

async fn wait_for_spawn_count(h: &DaemonHarness, min_count: usize) -> Vec<swarmoo_daemon::worker_runner::SpawnedWorkerCall> {
    for _ in 0..100 {
        let calls = h.workers().spawned_calls();
        if calls.len() >= min_count {
            return calls;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "timed out waiting for {min_count} worker spawns (got {})",
        h.workers().spawned_calls().len()
    );
}

async fn wait_for_orch_status(
    h: &DaemonHarness,
    run_id: &str,
    pred: impl Fn(OrchestrationRunStatus) -> bool,
) -> swarmoo_core::OrchestrationRunDetail {
    for _ in 0..120 {
        if let IpcResponse::OrchestrationRun(detail) = h
            .request(IpcRequest::OrchestrationGet {
                run_id: run_id.into(),
            })
            .await
            && pred(detail.summary.status)
        {
            return detail;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let final_resp = h
        .request(IpcRequest::OrchestrationGet {
            run_id: run_id.into(),
        })
        .await;
    panic!("timed out waiting for orchestration {run_id} status, last={final_resp:?}");
}

#[tokio::test]
async fn boost_validates_explore_candidates_and_fast_fails_l1_without_spawning_challenger() {
    use swarmoo_cli_adapter::WorkerStreamEvent;
    use swarmoo_core::{
        EngineKind, RatchetResult, RatchetSpec, StopReason,
    };
    use swarmoo_daemon::worker_runner::{ScriptedWorkerRun, WorkerExitStatus};

    let home = tempdir().unwrap();
    let git_repo = tempdir().unwrap();
    let _base = init_git_repo(git_repo.path());
    let nongit_repo = tempdir().unwrap();
    fs::write(nongit_repo.path().join("a.txt"), "hi").unwrap();

    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    h.cli_probe().set_engines([EngineKind::ClaudeCode, EngineKind::Codex]);
    let git_pid = setup_git_project(&h, "proj-boost-git", git_repo.path()).await;
    let nongit_pid = setup_git_project(&h, "proj-boost-ng", nongit_repo.path()).await;

    // Invalid explore_candidates (0 and 4).
    for bad in [0, 4] {
        let resp = h
            .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
                project_id: git_pid.clone(),
                strategy: OrchestrationStrategyInput::Boost,
                objective: "bad explore".into(),
                constraints: vec![],
                spec_key: None,
                criteria: vec![],
                inline_ratchets: vec![],
                milestones: vec![],
                swarm_tasks: vec![],
                config: OrchestrationConfig {
                    explore_candidates: bad,
                    ..Default::default()
                },
            }))
            .await;
        assert!(
            matches!(resp, IpcResponse::Error { ref code, .. } if code == "invalid_explore_candidates"),
            "expected invalid_explore_candidates for {bad}, got {resp:?}"
        );
    }

    // explore_candidates > 1 on non-Git repo rejected.
    let ng_resp = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: nongit_pid,
            strategy: OrchestrationStrategyInput::Boost,
            objective: "bad explore nongit".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                explore_candidates: 2,
                ..Default::default()
            },
        }))
        .await;
    assert!(
        matches!(ng_resp, IpcResponse::Error { ref code, .. } if code == "explore_requires_git_repo_with_head"),
        "expected explore_requires_git_repo_with_head, got {ng_resp:?}"
    );

    // L1 always fails -> fast-fail directly to Improving -> StoppedByLimit with ZERO Challenger spawns.
    h.ratchets().set_result(
        "fail-test",
        RatchetResult {
            ratchet_id: "fail-test".into(),
            command: "false".into(),
            exit_code: 1,
            timed_out: false,
            duration_ms: 1,
            summary: "unit test failed".into(),
            verified_by_daemon: true,
        },
    );
    for sid in ["s1", "s2"] {
        h.workers().enqueue_run(ScriptedWorkerRun {
            events: vec![WorkerStreamEvent::SessionStarted {
                cli_session_id: sid.into(),
            }],
            exit_status: WorkerExitStatus {
                exit_code: Some(0),
                cancelled: false,
            },
        });
    }

    let detail = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: git_pid,
            strategy: OrchestrationStrategyInput::Boost,
            objective: "fix bug".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![RatchetSpec {
                id: "fail-test".into(),
                command: "false".into(),
                args: vec![],
                timeout_secs: 5,
                working_subdir: None,
            }],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_rounds: 2,
                plateau_limit: 5,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = detail.summary.id.clone();

    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    let _ = wait_for_spawn_count(&h, 1).await;
    // Wait for round 1 to fail L1 and move to round 2 Improving.
    for _ in 0..80 {
        if let IpcResponse::OrchestrationRun(d) = h
            .request(IpcRequest::OrchestrationGet {
                run_id: run_id.clone(),
            })
            .await
            && d.summary.current_round == 2
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    let final_detail =
        wait_for_orch_status(&h, &run_id, |s| s == OrchestrationRunStatus::StoppedByLimit).await;
    assert_eq!(
        final_detail.summary.stop_reason,
        Some(StopReason::MaxRoundsReached)
    );
    assert!(final_detail.summary.branch.is_some());
    assert!(
        final_detail
            .worker_runs
            .iter()
            .all(|w| w.role != WorkerRunRole::Challenger),
        "L1 fast-fail must spawn ZERO Challengers, got {:?}",
        final_detail.worker_runs
    );

    h.shutdown().await;
}

#[derive(Clone, Default)]
struct LiveGatedBackend {
    inner: std::sync::Arc<parking_lot::Mutex<LiveGatedState>>,
}

#[derive(Default)]
struct LiveGatedState {
    queue: std::collections::VecDeque<(String, bool)>,
    calls: Vec<swarmoo_daemon::worker_runner::SpawnedWorkerCall>,
    gates: Vec<std::sync::Arc<tokio::sync::Notify>>,
}

impl LiveGatedBackend {
    fn enqueue(&self, session_id: &str, hold_until_release: bool) {
        self.inner
            .lock()
            .queue
            .push_back((session_id.to_string(), hold_until_release));
    }

    fn calls(&self) -> Vec<swarmoo_daemon::worker_runner::SpawnedWorkerCall> {
        self.inner.lock().calls.clone()
    }

    fn release_all(&self) {
        for g in self.inner.lock().gates.drain(..) {
            g.notify_waiters();
        }
    }
}

struct LiveGatedHandle {
    session_id: Option<String>,
    gate: Option<std::sync::Arc<tokio::sync::Notify>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl swarmoo_daemon::worker_runner::WorkerHandle for LiveGatedHandle {
    fn next_event(
        &mut self,
    ) -> swarmoo_daemon::worker_runner::WorkerFuture<'_, Option<swarmoo_cli_adapter::WorkerStreamEvent>>
    {
        Box::pin(async move {
            if let Some(sid) = self.session_id.take() {
                return Some(swarmoo_cli_adapter::WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid,
                });
            }
            if let Some(gate) = self.gate.take() {
                gate.notified().await;
            }
            None
        })
    }

    fn cancel(&mut self) -> swarmoo_daemon::worker_runner::WorkerFuture<'_, std::io::Result<()>> {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(g) = self.gate.take() {
            g.notify_waiters();
        }
        Box::pin(async { Ok(()) })
    }

    fn exit_status(
        &mut self,
    ) -> swarmoo_daemon::worker_runner::WorkerFuture<
        '_,
        std::io::Result<swarmoo_daemon::worker_runner::WorkerExitStatus>,
    > {
        let cancelled = self.cancelled.load(std::sync::atomic::Ordering::Acquire);
        Box::pin(async move {
            Ok(swarmoo_daemon::worker_runner::WorkerExitStatus {
                exit_code: Some(0),
                cancelled,
            })
        })
    }
}

impl swarmoo_daemon::worker_runner::WorkerBackend for LiveGatedBackend {
    fn spawn(
        &self,
        run_id: &str,
        engine: swarmoo_core::EngineKind,
        plan: swarmoo_cli_adapter::WorkerLaunchPlan,
    ) -> swarmoo_daemon::worker_runner::WorkerFuture<
        '_,
        std::io::Result<Box<dyn swarmoo_daemon::worker_runner::WorkerHandle>>,
    > {
        let mut st = self.inner.lock();
        let (sid, hold) = st
            .queue
            .pop_front()
            .unwrap_or_else(|| (format!("auto-sid-{}", st.calls.len()), false));
        let gate = if hold {
            let g = std::sync::Arc::new(tokio::sync::Notify::new());
            st.gates.push(std::sync::Arc::clone(&g));
            Some(g)
        } else {
            None
        };
        st.calls.push(swarmoo_daemon::worker_runner::SpawnedWorkerCall {
            run_id: run_id.to_string(),
            engine,
            plan,
            cancelled: false,
        });
        Box::pin(async move {
            Ok(Box::new(LiveGatedHandle {
                session_id: Some(sid),
                gate,
                cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }) as Box<dyn swarmoo_daemon::worker_runner::WorkerHandle>)
        })
    }
}

async fn start_live_boost_core(
    home: &Path,
    engines: impl IntoIterator<Item = swarmoo_core::EngineKind>,
) -> (std::sync::Arc<swarmoo_daemon::core::DaemonCore>, LiveGatedBackend) {
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_quota::OsProbeEnv;
    use swarmoo_tunnel::DefaultTunnelBackend;
    let backend = LiveGatedBackend::default();
    let (shutdown_tx, _rx) = tokio::sync::watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.to_path_buf()),
        DaemonDeps {
            pty_backend: std::sync::Arc::new(ScriptedPtyBackend::new()),
            worker_backend: std::sync::Arc::new(backend.clone()),
            ratchet_runner: std::sync::Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: std::sync::Arc::new(StaticCliProbe::new(engines)),
            probe_env: std::sync::Arc::new(OsProbeEnv),
            tunnel_backend: std::sync::Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: std::time::Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();
    (core, backend)
}

async fn wait_for_gated_spawns(
    backend: &LiveGatedBackend,
    min_count: usize,
) -> Vec<swarmoo_daemon::worker_runner::SpawnedWorkerCall> {
    for _ in 0..100 {
        let calls = backend.calls();
        if calls.len() >= min_count {
            return calls;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {min_count} gated spawns");
}

async fn wait_for_boost_phase(
    core: &std::sync::Arc<swarmoo_daemon::core::DaemonCore>,
    run_id: &str,
    expected: &str,
) {
    for _ in 0..100 {
        if let Ok(Some(rec)) = core.store().get_orchestration_run(run_id)
            && rec
                .paused_cursor_json
                .as_ref()
                .and_then(|v| v.get("boost_phase"))
                .and_then(|v| v.as_str())
                == Some(expected)
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for boost phase {expected}");
}

async fn wait_for_core_orch_status(
    core: &std::sync::Arc<swarmoo_daemon::core::DaemonCore>,
    run_id: &str,
    expected: OrchestrationRunStatus,
) -> swarmoo_core::OrchestrationRunDetail {
    for _ in 0..100 {
        if let IpcResponse::OrchestrationRun(d) = core
            .handle_request(IpcRequest::OrchestrationGet {
                run_id: run_id.into(),
            })
            .await
            && d.summary.status == expected
        {
            return d;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for orch {run_id} status {expected:?}");
}

async fn setup_git_project_core(
    core: &std::sync::Arc<swarmoo_daemon::core::DaemonCore>,
    id: &str,
    repo: &Path,
) -> String {
    match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some(id.into()),
            name: id.into(),
            primary_repo_path: repo.to_path_buf(),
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
    }
}

#[tokio::test]
async fn boost_converges_after_challenger_blocker_and_detects_plateau_with_best_commit() {
    use swarmoo_core::{AuditLayer, EngineKind, ReviewFinding, ReviewSeverity, StopReason};

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let (core, backend) =
        start_live_boost_core(home.path(), [EngineKind::ClaudeCode, EngineKind::Codex]).await;
    let pid = setup_git_project_core(&core, "proj-boost-conv", repo.path()).await;

    // 1. Round 1 author -> L1 pass -> live Challenger rejects with BLOCKER -> Round 2 author -> live Challenger approves -> Completed.
    backend.enqueue("author-sess-1", false);
    let run_detail = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Boost,
            objective: "hard alg".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_rounds: 3,
                plateau_limit: 3,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = run_detail.summary.id.clone();

    core.dispatch_scheduler(core.now_utc_ts()).await;
    wait_for_boost_phase(&core, &run_id, "challenging").await;

    // Live Challenger 1 (must use distinct engine Codex & distinct session).
    backend.enqueue("challenger-sess-1", true);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 2).await;
    let chal1_tok = find_worker_token(&calls[1]);
    assert_eq!(calls[1].engine, EngineKind::Codex);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Rejection without BLOCKER fails with 400 invalid_rejection_without_blocker.
    let bad_rej = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: false,
                summary: "bad reject".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&chal1_tok),
        )
        .await;
    assert!(
        matches!(bad_rej, IpcResponse::Error { ref code, .. } if code == "invalid_rejection_without_blocker"),
        "got {bad_rej:?}"
    );

    // Valid rejection with BLOCKER preserves best_verified_commit_sha and advances to round 2.
    let rej_ok = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: false,
                summary: "missing edge case".into(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "handle empty input".into(),
                    adjudication: None,
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(&chal1_tok),
        )
        .await;
    assert!(matches!(rej_ok, IpcResponse::AuditVerdict(v) if !v.approved));
    backend.release_all();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let after_r1 = match core
        .handle_request(IpcRequest::OrchestrationGet {
            run_id: run_id.clone(),
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(after_r1.summary.current_round, 2);
    assert!(after_r1.best_verified_commit_sha.is_some());

    // Round 2 author + live Challenger 2 approve -> Completed!
    backend.enqueue("author-sess-1", false);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let _ = wait_for_gated_spawns(&backend, 3).await;
    wait_for_boost_phase(&core, &run_id, "challenging").await;

    backend.enqueue("challenger-sess-2", true);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 4).await;
    let chal2_tok = find_worker_token(&calls[3]);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let approve = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: true,
                summary: "all blockers fixed".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&chal2_tok),
        )
        .await;
    assert!(matches!(approve, IpcResponse::AuditVerdict(v) if v.approved));
    backend.release_all();
    let done =
        wait_for_core_orch_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert!(done.best_verified_commit_sha.is_some());

    // 2. Plateau test: identical diff_digest across rounds halts at StoppedByLimit(PlateauDetected).
    let plat_run = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Boost,
            objective: "plateau test".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_rounds: 5,
                plateau_limit: 1,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let plat_id = plat_run.summary.id.clone();

    backend.enqueue("plat-a1", false);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    wait_for_boost_phase(&core, &plat_id, "challenging").await;

    backend.enqueue("plat-c1", true);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 6).await;
    let plat_chal = find_worker_token(&calls[5]);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let _ = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: plat_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: false,
                summary: "still broken".into(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "unchanged".into(),
                    adjudication: None,
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(&plat_chal),
        )
        .await;
    backend.release_all();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    backend.enqueue("plat-a1", false);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let plat_done =
        wait_for_core_orch_status(&core, &plat_id, OrchestrationRunStatus::StoppedByLimit).await;
    assert_eq!(plat_done.summary.stop_reason, Some(StopReason::PlateauDetected));
    assert!(plat_done.best_verified_commit_sha.is_some());

    core.shutdown().await;
}

#[tokio::test]
async fn boost_exploration_fanout_promotes_winner_and_tears_down_losers() {
    use swarmoo_core::{AuditLayer, EngineKind};

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let (core, backend) =
        start_live_boost_core(home.path(), [EngineKind::ClaudeCode, EngineKind::Codex]).await;
    let pid = setup_git_project_core(&core, "proj-explore", repo.path()).await;

    backend.enqueue("cand1-sid", false);
    backend.enqueue("cand2-sid", false);

    let detail = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Boost,
            objective: "explore best".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                explore_candidates: 2,
                max_rounds: 2,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = detail.summary.id.clone();

    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 2).await;
    let cand1_wt = calls[0].plan.cwd.clone();
    let cand2_wt = calls[1].plan.cwd.clone();
    assert_ne!(cand1_wt, cand2_wt);

    wait_for_boost_phase(&core, &run_id, "challenging").await;

    backend.enqueue("judge-sid", true);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 3).await;
    let judge_tok = find_worker_token(&calls[2]);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let res = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: true,
                summary: "cand-2 is cleaner".into(),
                findings: vec![],
                winner_candidate: Some("cand-2".into()),
            },
            Some(&judge_tok),
        )
        .await;
    assert!(
        matches!(res, IpcResponse::AuditVerdict(ref v) if v.approved && v.winner_candidate.as_deref() == Some("cand-2")),
        "got {res:?}"
    );
    backend.release_all();

    let done = wait_for_core_orch_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert!(done.best_verified_commit_sha.is_some());
    assert!(!cand1_wt.exists(), "candidate 1 worktree must be torn down");
    assert!(!cand2_wt.exists(), "candidate 2 worktree must be torn down");

    core.shutdown().await;
}

#[tokio::test]
async fn swarm_validates_dag_runs_disjoint_parallel_serializes_nongit_and_fair_shares_projects() {
    use swarmoo_core::{ConfigPatch, EngineKind, SchedulerConfig};

    let home = tempdir().unwrap();
    let repo_a = tempdir().unwrap();
    let repo_b = tempdir().unwrap();
    let nongit_repo = tempdir().unwrap();
    let _base_a = init_git_repo(repo_a.path());
    let _base_b = init_git_repo(repo_b.path());
    fs::write(nongit_repo.path().join("x.txt"), "hello").unwrap();

    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    h.cli_probe().set_engines([EngineKind::ClaudeCode]);
    let pid_a = setup_git_project(&h, "proj-sw-a", repo_a.path()).await;
    let pid_b = setup_git_project(&h, "proj-sw-b", repo_b.path()).await;
    let pid_ng = setup_git_project(&h, "proj-sw-ng", nongit_repo.path()).await;

    // 1. Cycle rejected.
    let cyc = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_a.clone(),
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "cycle".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "a".into(),
                    title: "a".into(),
                    description: String::new(),
                    deps: vec!["b".into()],
                    scope: None,
                    write_allowlist: vec!["src/a.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "b".into(),
                    title: "b".into(),
                    description: String::new(),
                    deps: vec!["a".into()],
                    scope: None,
                    write_allowlist: vec!["src/b.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(matches!(cyc, IpcResponse::Error { ref code, .. } if code == "invalid_dag_cycle"));

    // 2. Dangling dep rejected.
    let unk = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_a.clone(),
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "unk".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "a".into(),
                title: "a".into(),
                description: String::new(),
                deps: vec!["missing".into()],
                scope: None,
                write_allowlist: vec!["src/a.rs".into()],
                lane: RiskLane::Fast,
                ratchets: vec![],
                criteria: vec![],
            }],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(matches!(unk, IpcResponse::Error { ref code, .. } if code == "unknown_dependency"));

    // 3. .swarmoo/** write_allowlist rejected.
    let bad_allow = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_a.clone(),
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "bad allow".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "a".into(),
                title: "a".into(),
                description: String::new(),
                deps: vec![],
                scope: None,
                write_allowlist: vec![".swarmoo/ratchets.yaml".into()],
                lane: RiskLane::Fast,
                ratchets: vec![],
                criteria: vec![],
            }],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(matches!(bad_allow, IpcResponse::Error { ref code, .. } if code == "invalid_write_allowlist"));

    // 4. Fair-share non-starvation: global_cap = 2, Swarm A has max_parallel_workers = 1 with 2 tasks, Swarm B has 1 task.
    let _ = h
        .request(IpcRequest::ConfigUpdate(ConfigPatch {
            scheduler: Some(SchedulerConfig {
                max_concurrent_workers: 2,
                maintenance_interval_secs: 3,
                default_ratchet_timeout_secs: 60,
            }),
            ..Default::default()
        }))
        .await;

    let run_a = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_a,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "swarm A".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "a1".into(),
                    title: "a1".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/a1.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "a2".into(),
                    title: "a2".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/a2.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig {
                max_parallel_workers: 1,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun A, got {other:?}"),
    };
    let run_b = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_b,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "swarm B".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "b1".into(),
                title: "b1".into(),
                description: String::new(),
                deps: vec![],
                scope: None,
                write_allowlist: vec!["src/b1.rs".into()],
                lane: RiskLane::Fast,
                ratchets: vec![],
                criteria: vec![],
            }],
            config: OrchestrationConfig {
                max_parallel_workers: 1,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun B, got {other:?}"),
    };

    // Namespaced task IDs verified.
    let tasks_a = h
        .core()
        .store()
        .list_tasks_by_orchestration(&run_a.summary.id, None)
        .unwrap();
    assert!(tasks_a.iter().any(|t| t.id == format!("{}:a1", run_a.summary.id)));
    assert!(tasks_a.iter().any(|t| t.id == format!("{}:a2", run_a.summary.id)));

    // First dispatch must run 1 task from A AND 1 task from B (never starving B!).
    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    let calls = wait_for_spawn_count(&h, 2).await;
    let spawned_orch_ids: Vec<_> = calls
        .iter()
        .filter_map(|c| {
            c.plan
                .env
                .iter()
                .find(|(k, _)| k == "SWARMOO_ORCHESTRATION_ID")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert!(spawned_orch_ids.contains(&run_a.summary.id));
    assert!(spawned_orch_ids.contains(&run_b.summary.id));

    // Wait for B to complete and dispatch A's second task -> A completes.
    let _ = wait_for_orch_status(&h, &run_b.summary.id, |s| s == OrchestrationRunStatus::Completed).await;
    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    let _ = wait_for_orch_status(&h, &run_a.summary.id, |s| s == OrchestrationRunStatus::Completed).await;

    // 5. Non-Git project with 2 disjoint-allowlist tasks serializes via project-wide lease.
    let ng_run = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid_ng,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "nongit serialize".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "n1".into(),
                    title: "n1".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["a.txt".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "n2".into(),
                    title: "n2".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["b.txt".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig {
                max_parallel_workers: 2,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun ng, got {other:?}"),
    };
    let before_ng = h.workers().spawned_calls().len();
    h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
    // Only 1 task may hold the non-Git project-wide lease simultaneously.
    assert_eq!(h.workers().spawned_calls().len() - before_ng, 1);
    for _ in 0..80 {
        h.core().dispatch_scheduler(h.core().now_utc_ts()).await;
        if let Ok(Some(r)) = h.core().store().get_orchestration_run(&ng_run.summary.id)
            && r.status == OrchestrationRunStatus::Completed
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let ng_done =
        wait_for_orch_status(&h, &ng_run.summary.id, |s| s == OrchestrationRunStatus::Completed).await;
    assert_eq!(ng_done.summary.status, OrchestrationRunStatus::Completed);

    h.shutdown().await;
}

#[tokio::test]
async fn stall_monitor_handles_unanswered_mention_idle_reap_and_dead_end_dag() {
    use chrono::{TimeZone, Utc};
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent};
    use swarmoo_core::{EngineKind, TaskStatus};
    use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
    use swarmoo_daemon::debug_api::DebugApiConfig;
    use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
    use swarmoo_daemon::ratchet::ScriptedRatchetRunner;
    use swarmoo_daemon::scheduler::StaticCliProbe;
    use swarmoo_daemon::worker_runner::{
        WorkerBackend, WorkerExitStatus, WorkerFuture, WorkerHandle,
    };
    use swarmoo_quota::{FixtureProbeEnv, QuotaRoots};
    use swarmoo_tunnel::DefaultTunnelBackend;
    use tokio::sync::watch;

    struct SilentCancelHandle {
        cancelled: Arc<AtomicBool>,
    }
    impl WorkerHandle for SilentCancelHandle {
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
                    exit_code: Some(137),
                    cancelled,
                })
            })
        }
    }

    #[derive(Clone)]
    struct SilentOnceBackend {
        cancelled: Arc<AtomicBool>,
    }
    impl WorkerBackend for SilentOnceBackend {
        fn spawn(
            &self,
            _run_id: &str,
            _engine: EngineKind,
            _plan: WorkerLaunchPlan,
        ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
            let c = Arc::clone(&self.cancelled);
            Box::pin(async move {
                Ok(Box::new(SilentCancelHandle { cancelled: c }) as Box<dyn WorkerHandle>)
            })
        }
    }

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let probe = Arc::new(FixtureProbeEnv::new(
        t0,
        QuotaRoots {
            codex_homes: vec![],
            claude_config_dirs: vec![],
            agy_bin: None,
        },
    ));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, _rx) = watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.path().to_path_buf()),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(SilentOnceBackend {
                cancelled: Arc::clone(&cancelled),
            }),
            ratchet_runner: Arc::new(ScriptedRatchetRunner::new()),
            cli_probe: Arc::new(StaticCliProbe::new([EngineKind::ClaudeCode])),
            probe_env: probe,
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: Some("127.0.0.1:0".into()),
            options: DaemonOptions {
                submit_delay: std::time::Duration::ZERO,
                enable_os_inhibit: false,
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();

    let pid = match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-stall".into()),
            name: "stall".into(),
            primary_repo_path: repo.path().to_path_buf(),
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

    let run = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "stall checks".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "t1".into(),
                    title: "active task".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/t1.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t2".into(),
                    title: "blocked downstream".into(),
                    description: String::new(),
                    deps: vec!["t1".into()],
                    scope: None,
                    write_allowlist: vec!["src/t2.rs".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig {
                mention_timeout_secs: 100,
                worker_idle_timeout_secs: 200,
                max_stall_nudges: 1,
                stall_nudge_cooldown_secs: 50,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = run.summary.id.clone();

    // Dispatch t1 (silent active worker); t2 stays Blocked.
    let base_ts = t0.timestamp();
    core.dispatch_scheduler(base_ts).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // 1. UnansweredMention: post mentioning both active t1 and Blocked t2.
    let _ = core
        .handle_request(IpcRequest::SwarmBusPost {
            run_id: run_id.clone(),
            channel: None,
            kind: SwarmBusKind::Challenge,
            content: "status?".into(),
            mentions: vec!["t1".into(), "t2".into()],
            reply_to_seq: None,
            requires_ack: Some(true),
        })
        .await;

    // Before timeout -> zero stall records.
    core.maintenance_tick(base_ts + 50).await;
    assert!(core.store().list_swarm_stall_records(&run_id, None).unwrap().is_empty());

    // After mention_timeout (100s): t1 gets 1 StallAlert + follow-up; Blocked t2 is IGNORED!
    core.maintenance_tick(base_ts + 120).await;
    let stalls = core.store().list_swarm_stall_records(&run_id, None).unwrap();
    assert_eq!(stalls.len(), 1);
    assert_eq!(stalls[0].stall_kind, "unanswered_mention");
    assert_eq!(stalls[0].target_id, format!("{run_id}:t1"));
    assert_eq!(stalls[0].nudge_count, 1);

    // Within cooldown -> NOT nudged again.
    core.maintenance_tick(base_ts + 140).await;
    let stalls_cd = core.store().list_swarm_stall_records(&run_id, None).unwrap();
    assert_eq!(stalls_cd[0].nudge_count, 1);
    assert!(!stalls_cd[0].escalated);

    // 2. IdleWithUnfinishedTasks (200s): preempts silent worker & confirms cancel().
    core.maintenance_tick(base_ts + 250).await;
    assert!(
        cancelled.load(Ordering::Acquire),
        "idle stall monitor must cancel and await reap of silent worker"
    );
    let bus_msgs = core
        .store()
        .list_swarm_bus_messages(&run_id, None, None, None)
        .unwrap();
    assert!(bus_msgs.iter().any(|m| m.kind == SwarmBusKind::StallAlert));

    // 3. DeadEndDag: mark t1 Escalated with pow_status="cancelled" while t2 is Blocked -> immediate run Escalation!
    let mut t1 = core.store().get_task(&format!("{run_id}:t1")).unwrap().unwrap();
    t1.status = TaskStatus::Escalated;
    t1.pow_status = Some("cancelled".into());
    t1.active_run_ids.clear();
    core.store().upsert_task(t1).await.unwrap();

    core.maintenance_tick(base_ts + 260).await;
    let run_after = core.store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(run_after.status, OrchestrationRunStatus::Escalated);
    let dead_end_records = core
        .store()
        .list_swarm_stall_records(&run_id, Some(true))
        .unwrap();
    assert!(dead_end_records.iter().any(|r| r.stall_kind == "dead_end_dag"));

    core.shutdown().await;
}

#[tokio::test]
async fn boost_challenger_self_drop_stale_round_stopped_resume_drop_convergence_and_swarm_review() {
    use swarmoo_core::{
        AuditLayer, BudgetTopUp, EngineKind, FindingAdjudication, ReviewFinding, ReviewSeverity,
        StopReason, TaskStatus,
    };

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let (core, backend) =
        start_live_boost_core(home.path(), [EngineKind::ClaudeCode, EngineKind::Codex]).await;
    let pid = setup_git_project_core(&core, "proj-boost-reg", repo.path()).await;

    // 1. Boost run with max_rounds=1: test self-drop rejection, stale token rejection,
    // StoppedByLimit -> Resume recovery, and Human Drop convergence!
    backend.enqueue("b-a1", false);
    let run_detail = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Boost,
            objective: "boost regressions".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_rounds: 1,
                plateau_limit: 5,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = run_detail.summary.id.clone();

    core.dispatch_scheduler(core.now_utc_ts()).await;
    wait_for_boost_phase(&core, &run_id, "challenging").await;

    backend.enqueue("b-c1", true);
    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 2).await;
    let chal1_tok = find_worker_token(&calls[1]);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Worker cannot self-drop a BLOCKER on submission.
    let self_drop = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: false,
                summary: "sneaky".into(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "try self-drop".into(),
                    adjudication: Some(FindingAdjudication::Drop),
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(&chal1_tok),
        )
        .await;
    assert!(
        matches!(self_drop, IpcResponse::Error { ref code, .. } if code == "forbidden_worker_action"),
        "expected forbidden_worker_action on self-drop, got {self_drop:?}"
    );

    // Legitimate BLOCKER rejection on round 1/1 -> StoppedByLimit(MaxRoundsReached), keeping boost_runtime.
    let rej = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: false,
                summary: "needs fix".into(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "missing guard".into(),
                    adjudication: None,
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(&chal1_tok),
        )
        .await;
    assert!(matches!(rej, IpcResponse::AuditVerdict(v) if !v.approved));
    backend.release_all();

    let stopped =
        wait_for_core_orch_status(&core, &run_id, OrchestrationRunStatus::StoppedByLimit).await;
    assert_eq!(stopped.summary.stop_reason, Some(StopReason::MaxRoundsReached));

    // Resume with extra_rounds=1 -> must rehydrate & dispatch a fresh author worker cleanly!
    let resumed = core
        .handle_request(IpcRequest::OrchestrationResume {
            run_id: run_id.clone(),
            steering_note: Some("add guard".into()),
            add_constraints: vec![],
            budget_top_up: Some(BudgetTopUp {
                extra_rounds: Some(1),
                ..Default::default()
            }),
            retry_milestone_id: None,
        })
        .await;
    assert!(matches!(resumed, IpcResponse::OrchestrationRun(d) if d.summary.status == OrchestrationRunStatus::Running));

    // Stale round-1 token is rejected outside Challenging / on stale round.
    let stale = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "__boost__".into(),
                layer: AuditLayer::Challenge,
                approved: true,
                summary: "stale".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&chal1_tok),
        )
        .await;
    assert!(
        matches!(stale, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"),
        "expected untrusted_audit_origin for stale challenger token, got {stale:?}"
    );

    // Human Drops the round-1 BLOCKER on __boost__ -> converges and completes Boost!
    let dropped = core
        .handle_request(IpcRequest::OrchestrationAdjudicateFinding {
            run_id: run_id.clone(),
            milestone_scope: "__boost__".into(),
            audit_attempt: 1,
            layer: AuditLayer::Challenge,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("accepted risk".into()),
        })
        .await;
    assert!(matches!(dropped, IpcResponse::AuditVerdict(_)));
    let completed =
        wait_for_core_orch_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert_eq!(completed.summary.status, OrchestrationRunStatus::Completed);

    // 2. Swarm Standard lane subtask MUST enter Reviewing (not auto-Done after L1) and complete
    // only after clean-room Reviewer approves.
    backend.enqueue("sw-impl-1", false);
    backend.enqueue("sw-rev-1", true);
    let sw_detail = match core
        .handle_request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "swarm standard review gate".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "s1".into(),
                title: "guarded slice".into(),
                description: String::new(),
                deps: vec![],
                scope: None,
                write_allowlist: vec!["src/**".into()],
                lane: RiskLane::Standard,
                criteria: vec![],
                ratchets: vec![],
            }],
            config: OrchestrationConfig::default(),
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let sw_id = sw_detail.summary.id.clone();

    core.dispatch_scheduler(core.now_utc_ts()).await;
    let calls = wait_for_gated_spawns(&backend, 4).await;
    let rev_tok = find_worker_token(&calls[3]);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let task_before = core.store().get_task(&format!("{sw_id}:s1")).unwrap().unwrap();
    assert_eq!(
        task_before.status,
        TaskStatus::Reviewing,
        "Standard-lane Swarm task must wait in Reviewing before merge"
    );

    let rev_ok = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: sw_id.clone(),
                milestone_scope: "s1".into(),
                layer: AuditLayer::SpecConformance,
                approved: true,
                summary: "looks good".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&rev_tok),
        )
        .await;
    assert!(matches!(rev_ok, IpcResponse::AuditVerdict(v) if v.approved));
    backend.release_all();
    let sw_done = wait_for_core_orch_status(&core, &sw_id, OrchestrationRunStatus::Completed).await;
    assert_eq!(sw_done.summary.status, OrchestrationRunStatus::Completed);

    core.shutdown().await;
}
