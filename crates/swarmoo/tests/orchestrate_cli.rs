use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use swarmoo_core::{
    AuditLayer, BudgetTopUp, CompletionCriterion, FindingAdjudication, IpcClient, IpcFrame,
    IpcListener, IpcRequest, IpcResponse, JrpgTheme, MergePolicy, OrchestrationRunStatus,
    OrchestrationStrategyInput, PlanProposal, ProjectSpec, ReviewFinding, ReviewSeverity,
    SafetyMode, SwarmBusKind, SwarmooPaths, read_frame, write_frame,
};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_swarmoo")
}

#[derive(Clone, Debug)]
struct CapturedFrame {
    req: IpcRequest,
    worker_token: Option<String>,
}

struct FakeIpcServer {
    _dir: tempfile::TempDir,
    home: std::path::PathBuf,
    captured: Arc<Mutex<Vec<CapturedFrame>>>,
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeIpcServer {
    fn start(responder: impl Fn(&IpcRequest) -> IpcResponse + Send + Sync + 'static) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let paths = SwarmooPaths::from_home(&home);
        fs::create_dir_all(paths.home()).unwrap();
        let sock = paths.ipc_socket();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_bg = Arc::clone(&captured);
        let responder = Arc::new(responder);
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();

        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = IpcListener::bind(&sock).await.unwrap();
                let _ = ready_tx.send(());
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        accepted = listener.accept() => {
                            let Ok(mut stream) = accepted else { break };
                            let captured_conn = Arc::clone(&captured_bg);
                            let resp_fn = Arc::clone(&responder);
                            tokio::spawn(async move {
                                while let Ok(Some(frame)) = read_frame::<_, IpcFrame>(&mut stream).await {
                                    if let IpcFrame::Request { id, req, worker_token } = frame {
                                        let resp = resp_fn(&req);
                                        captured_conn.lock().unwrap().push(CapturedFrame {
                                            req,
                                            worker_token,
                                        });
                                        let _ = write_frame(
                                            &mut stream,
                                            &IpcFrame::Response { id, resp },
                                        ).await;
                                    }
                                }
                            });
                        }
                    }
                }
            });
        });

        ready_rx.recv().unwrap();
        Self {
            _dir: dir,
            home,
            captured,
            stop_tx: Some(stop_tx),
            thread: Some(thread),
        }
    }

    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(bin());
        cmd.current_dir("/")
            .env("SWARMOO_HOME", &self.home)
            .env_remove("SWARMOO_WORKER_TOKEN")
            .env_remove("SWARMOO_PROJECT_ID")
            .env_remove("SWARMOO_BOT_ID")
            .env_remove("SWARMOO_RUN_ID")
            .args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn take_captured(&self) -> Vec<CapturedFrame> {
        std::mem::take(&mut *self.captured.lock().unwrap())
    }
}

impl Drop for FakeIpcServer {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn ack_ok() -> IpcResponse {
    IpcResponse::Ack {
        message: "ok".into(),
    }
}

#[test]
fn orchestrate_start_and_goal_alias_normalize_criteria_and_ratchet_cmds() {
    let server = FakeIpcServer::start(|_| ack_ok());

    let start_out = server.run(
        &[
            "orchestrate",
            "start",
            "--project",
            "proj-a",
            "--strategy",
            "boost",
            "--objective",
            "Fix parser edge case",
            "--constraint",
            "keep public API unchanged",
            "--criterion",
            "file:src/lib.rs",
            "--criterion",
            r#"{"kind":"max_diff_lines","max_lines":120}"#,
            "--ratchet-cmd",
            "cargo test --offline",
            "--spec-file",
            "docs/spec.md",
            "--explore-candidates",
            "2",
            "--max-rounds",
            "4",
            "--plateau-limit",
            "2",
            "--max-parallel",
            "3",
            "--max-generations",
            "5",
            "--auto-decompose",
            "--require-plan-approval",
            "--allow-test-modification",
            "--protected-path",
            "Cargo.lock",
            "--merge-policy",
            "fast_forward_base",
        ],
        &[],
    );
    assert!(
        start_out.status.success(),
        "orchestrate start failed: stderr={} stdout={}",
        String::from_utf8_lossy(&start_out.stderr),
        String::from_utf8_lossy(&start_out.stdout)
    );

    let frames = server.take_captured();
    assert_eq!(frames.len(), 1);
    match &frames[0].req {
        IpcRequest::OrchestrationStart(spec) => {
            assert_eq!(spec.project_id, "proj-a");
            assert_eq!(spec.strategy, OrchestrationStrategyInput::Boost);
            assert_eq!(spec.objective, "Fix parser edge case");
            assert_eq!(spec.constraints, vec!["keep public API unchanged"]);
            assert_eq!(spec.spec_key.as_deref(), Some("docs/spec.md"));
            assert_eq!(spec.inline_ratchets.len(), 1);
            let r = &spec.inline_ratchets[0];
            assert_eq!(r.command, "sh");
            assert_eq!(r.args, vec!["-c", "cargo test --offline"]);
            assert_eq!(
                spec.criteria,
                vec![
                    CompletionCriterion::FileExists {
                        path: "src/lib.rs".into(),
                    },
                    CompletionCriterion::MaxDiffLines { max_lines: 120 },
                    CompletionCriterion::RatchetPass {
                        ratchet_id: r.id.clone(),
                    },
                ]
            );
            assert_eq!(spec.config.explore_candidates, 2);
            assert_eq!(spec.config.max_rounds, 4);
            assert_eq!(spec.config.plateau_limit, 2);
            assert_eq!(spec.config.max_parallel_workers, 3);
            assert_eq!(spec.config.max_generations, 5);
            assert!(spec.config.auto_decompose);
            assert!(spec.config.require_plan_approval);
            assert!(spec.config.allow_test_modification);
            assert_eq!(spec.config.protected_paths, vec!["Cargo.lock"]);
            assert_eq!(spec.config.merge_policy, MergePolicy::FastForwardBase);
        }
        other => panic!("unexpected req: {other:?}"),
    }

    // Goal alias with --ratchet-cmd alone satisfies >= 1 criterion requirement.
    let goal_out = server.run(
        &[
            "goal",
            "--project",
            "proj-a",
            "--objective",
            "Ship feature X",
            "--ratchet-cmd",
            "cargo test -p foo",
        ],
        &[],
    );
    assert!(
        goal_out.status.success(),
        "goal failed: stderr={} stdout={}",
        String::from_utf8_lossy(&goal_out.stderr),
        String::from_utf8_lossy(&goal_out.stdout)
    );
    let goal_frames = server.take_captured();
    assert_eq!(goal_frames.len(), 1);
    match &goal_frames[0].req {
        IpcRequest::OrchestrationStart(spec) => {
            assert_eq!(spec.strategy, OrchestrationStrategyInput::Goal);
            assert_eq!(spec.project_id, "proj-a");
            assert_eq!(spec.objective, "Ship feature X");
            assert_eq!(spec.inline_ratchets.len(), 1);
            assert_eq!(
                spec.criteria,
                vec![CompletionCriterion::RatchetPass {
                    ratchet_id: spec.inline_ratchets[0].id.clone(),
                }]
            );
        }
        other => panic!("unexpected req: {other:?}"),
    }

    // Goal alias with neither --criterion nor --ratchet-cmd fails fast non-zero.
    let empty_goal = server.run(
        &["goal", "--project", "proj-a", "--objective", "No criteria"],
        &[],
    );
    assert!(!empty_goal.status.success());
    let stderr = String::from_utf8_lossy(&empty_goal.stderr);
    assert!(
        stderr.contains("goal_requires_completion_criterion"),
        "expected goal_requires_completion_criterion, got stderr={stderr}"
    );
    assert!(server.take_captured().is_empty());
}

#[test]
fn orchestrate_lifecycle_controls_handoff_and_worker_list_filter() {
    let server = FakeIpcServer::start(|_| ack_ok());

    for args in [
        &[
            "orchestrate",
            "list",
            "--project",
            "all",
            "--strategy",
            "goal",
            "--status",
            "running",
            "--limit",
            "25",
        ][..],
        &["orchestrate", "show", "teamwork-123"][..],
        &["orchestrate", "pause", "teamwork-123", "--reason", "lunch"][..],
        &[
            "orchestrate",
            "resume",
            "teamwork-123",
            "--steering",
            "focus on parser",
            "--add-constraint",
            "no unsafe code",
            "--add-constraint",
            "keep CLI flags stable",
            "--extra-rounds",
            "2",
            "--extra-generations",
            "1",
            "--extra-audit-attempts",
            "3",
            "--extra-wall-clock-secs",
            "600",
            "--extra-tokens",
            "50000",
            "--retry-milestone",
            "ms-2",
        ][..],
        &["orchestrate", "cancel", "teamwork-123"][..],
        &[
            "orchestrate",
            "rotate",
            "teamwork-123",
            "--reason",
            "manual_check",
        ][..],
        &[
            "orchestrate",
            "handoff",
            "teamwork-123",
            "--generation",
            "2",
            "--handoff-id",
            "ho-abc",
        ][..],
        &[
            "worker",
            "list",
            "--project",
            "proj-a",
            "--orchestration-run-id",
            "teamwork-123",
            "--limit",
            "10",
        ][..],
    ] {
        let out = server.run(args, &[]);
        assert!(
            out.status.success(),
            "cmd {args:?} failed: stderr={} stdout={}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let frames = server.take_captured();
    assert_eq!(frames.len(), 8);

    match &frames[0].req {
        IpcRequest::OrchestrationList {
            project_id,
            strategy,
            status,
            limit,
        } => {
            assert_eq!(*project_id, None);
            assert_eq!(*strategy, Some(OrchestrationStrategyInput::Goal));
            assert_eq!(*status, Some(OrchestrationRunStatus::Running));
            assert_eq!(*limit, Some(25));
        }
        other => panic!("frame 0 unexpected: {other:?}"),
    }
    assert_eq!(
        frames[1].req,
        IpcRequest::OrchestrationGet {
            run_id: "teamwork-123".into()
        }
    );
    assert_eq!(
        frames[2].req,
        IpcRequest::OrchestrationPause {
            run_id: "teamwork-123".into(),
            reason: Some("lunch".into())
        }
    );
    assert_eq!(
        frames[3].req,
        IpcRequest::OrchestrationResume {
            run_id: "teamwork-123".into(),
            steering_note: Some("focus on parser".into()),
            add_constraints: vec!["no unsafe code".into(), "keep CLI flags stable".into()],
            budget_top_up: Some(BudgetTopUp {
                extra_rounds: Some(2),
                extra_generations: Some(1),
                extra_audit_attempts: Some(3),
                extra_wall_clock_secs: Some(600),
                extra_tokens: Some(50000),
            }),
            retry_milestone_id: Some("ms-2".into()),
        }
    );
    assert_eq!(
        frames[4].req,
        IpcRequest::OrchestrationCancel {
            run_id: "teamwork-123".into()
        }
    );
    assert_eq!(
        frames[5].req,
        IpcRequest::OrchestrationRotate {
            run_id: "teamwork-123".into(),
            reason: Some("manual_check".into())
        }
    );
    assert_eq!(
        frames[6].req,
        IpcRequest::OrchestrationHandoffGet {
            run_id: "teamwork-123".into(),
            generation: Some(2),
            handoff_id: Some("ho-abc".into()),
        }
    );
    assert_eq!(
        frames[7].req,
        IpcRequest::WorkerRunList {
            project_id: Some("proj-a".into()),
            task_id: None,
            orchestration_run_id: Some("teamwork-123".into()),
            status: None,
            limit: Some(10),
        }
    );
}

#[test]
fn orchestrate_plan_audit_adjudicate_bus_and_start_json_inputs() {
    let server = FakeIpcServer::start(|_| ack_ok());
    let tmp = tempfile::tempdir().unwrap();
    let plan_file = tmp.path().join("plan.json");
    let findings_file = tmp.path().join("findings.json");
    let swarm_file = tmp.path().join("swarm.json");

    let plan_json = json!({
        "summary": "split into 1 milestone",
        "milestones": [{
            "id": "ms-1",
            "seq_order": 1,
            "title": "Core",
            "criteria": [{"kind": "clean_git_status"}]
        }],
        "proposed_ratchets": []
    });
    fs::write(&plan_file, plan_json.to_string()).unwrap();

    let findings_json = json!([{
        "severity": "blocker",
        "file": "src/lib.rs",
        "line": 12,
        "rationale": "panics on empty input"
    }]);
    fs::write(&findings_file, findings_json.to_string()).unwrap();

    let swarm_json = json!([{
        "local_task_id": "t1",
        "title": "Implement parser",
        "write_allowlist": ["src/**"]
    }]);
    fs::write(&swarm_file, swarm_json.to_string()).unwrap();

    let plan_path_str = plan_file.to_string_lossy().into_owned();
    let findings_at_str = format!("@{}", findings_file.to_string_lossy());
    let swarm_path_str = swarm_file.to_string_lossy().into_owned();
    let inline_plan = r#"{"summary":"inline","milestones":[],"proposed_ratchets":[]}"#;

    for args in [
        vec![
            "orchestrate",
            "start",
            "--project",
            "proj-a",
            "--strategy",
            "swarm",
            "--objective",
            "Parallel swarm",
            "--swarm-tasks-json",
            swarm_path_str.as_str(),
        ],
        vec!["orchestrate", "propose-plan", "orch-1", "--json", inline_plan],
        vec![
            "orchestrate",
            "propose-plan",
            "orch-1",
            "--json",
            plan_path_str.as_str(),
        ],
        vec![
            "orchestrate",
            "approve-plan",
            "orch-1",
            "--approve",
            "--note",
            "ship it",
        ],
        vec![
            "orchestrate",
            "approve-ratchet",
            "orch-1",
            "pr-7",
            "--reject",
            "--note",
            "too broad",
        ],
        vec![
            "orchestrate",
            "audit",
            "orch-1",
            "ms-1",
            "--layer",
            "spec_conformance",
            "--approved",
            "false",
            "--summary",
            "found panic",
            "--findings-json",
            findings_at_str.as_str(),
            "--winner",
            "cand-a",
        ],
        vec![
            "orchestrate",
            "adjudicate",
            "orch-1",
            "ms-1",
            "2",
            "adversarial_audit",
            "0",
            "--drop",
            "--note",
            "false positive",
        ],
        vec![
            "orchestrate",
            "bus",
            "post",
            "orch-1",
            "--channel",
            "coord",
            "--kind",
            "assign",
            "--content",
            "take parser",
            "--mention",
            "worker-1",
            "--mention",
            "worker-2",
            "--reply-to",
            "4",
            "--requires-ack",
            "true",
        ],
        vec![
            "orchestrate",
            "bus",
            "read",
            "orch-1",
            "--channel",
            "coord",
            "--since-seq",
            "4",
            "--limit",
            "20",
            "--mention",
            "worker-1",
        ],
        vec!["orchestrate", "bus", "ack", "orch-1", "5"],
    ] {
        let out = server.run(&args, &[]);
        assert!(
            out.status.success(),
            "cmd {args:?} failed: stderr={} stdout={}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let frames = server.take_captured();
    assert_eq!(frames.len(), 10);

    match &frames[0].req {
        IpcRequest::OrchestrationStart(spec) => {
            assert_eq!(spec.strategy, OrchestrationStrategyInput::Swarm);
            assert_eq!(spec.swarm_tasks.len(), 1);
            assert_eq!(spec.swarm_tasks[0].local_task_id, "t1");
        }
        other => panic!("frame 0 unexpected: {other:?}"),
    }
    assert_eq!(
        frames[1].req,
        IpcRequest::OrchestrationProposePlan {
            run_id: "orch-1".into(),
            proposal: PlanProposal {
                milestones: vec![],
                proposed_ratchets: vec![],
                summary: Some("inline".into()),
            },
        }
    );
    match &frames[2].req {
        IpcRequest::OrchestrationProposePlan { run_id, proposal } => {
            assert_eq!(run_id, "orch-1");
            assert_eq!(proposal.summary.as_deref(), Some("split into 1 milestone"));
            assert_eq!(proposal.milestones.len(), 1);
            assert_eq!(proposal.milestones[0].id, "ms-1");
        }
        other => panic!("frame 2 unexpected: {other:?}"),
    }
    assert_eq!(
        frames[3].req,
        IpcRequest::OrchestrationApprovePlan {
            run_id: "orch-1".into(),
            approved: true,
            note: Some("ship it".into()),
        }
    );
    assert_eq!(
        frames[4].req,
        IpcRequest::OrchestrationApproveRatchet {
            run_id: "orch-1".into(),
            proposed_ratchet_id: "pr-7".into(),
            approved: false,
            note: Some("too broad".into()),
        }
    );
    assert_eq!(
        frames[5].req,
        IpcRequest::OrchestrationAuditSubmit {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            layer: AuditLayer::SpecConformance,
            approved: false,
            summary: "found panic".into(),
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Blocker,
                file: Some("src/lib.rs".into()),
                line: Some(12),
                rationale: "panics on empty input".into(),
                adjudication: None,
                adjudication_note: None,
            }],
            winner_candidate: Some("cand-a".into()),
        }
    );
    assert_eq!(
        frames[6].req,
        IpcRequest::OrchestrationAdjudicateFinding {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 2,
            layer: AuditLayer::AdversarialAudit,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("false positive".into()),
        }
    );
    assert_eq!(
        frames[7].req,
        IpcRequest::SwarmBusPost {
            run_id: "orch-1".into(),
            channel: Some("coord".into()),
            kind: SwarmBusKind::Assign,
            content: "take parser".into(),
            mentions: vec!["worker-1".into(), "worker-2".into()],
            reply_to_seq: Some(4),
            requires_ack: Some(true),
        }
    );
    assert_eq!(
        frames[8].req,
        IpcRequest::SwarmBusRead {
            run_id: "orch-1".into(),
            channel: Some("coord".into()),
            since_seq: Some(4),
            limit: Some(20),
            mention_target: Some("worker-1".into()),
        }
    );
    assert_eq!(
        frames[9].req,
        IpcRequest::SwarmBusAck {
            run_id: "orch-1".into(),
            seq: 5,
        }
    );

    // Mutually exclusive flags fail fast without sending IPC.
    let bad_approve = server.run(
        &["orchestrate", "approve-plan", "orch-1", "--approve", "--reject"],
        &[],
    );
    assert!(!bad_approve.status.success());
    let bad_adj = server.run(
        &[
            "orchestrate",
            "adjudicate",
            "orch-1",
            "ms-1",
            "1",
            "spec_conformance",
            "0",
        ],
        &[],
    );
    assert!(!bad_adj.status.success());
    assert!(server.take_captured().is_empty());
}

#[test]
fn worker_token_forwards_on_all_cli_ipc_requests_and_errors_exit_nonzero() {
    let server = FakeIpcServer::start(|req| match req {
        IpcRequest::OrchestrationStart(_) => IpcResponse::Error {
            code: "goal_requires_completion_criterion".into(),
            message: "400 bad request".into(),
        },
        IpcRequest::InboxResolve { .. } => IpcResponse::Error {
            code: "forbidden_worker_action".into(),
            message: "403 forbidden".into(),
        },
        IpcRequest::OrchestrationResume { .. } => IpcResponse::Error {
            code: "pending_ratchet_approval".into(),
            message: "409 conflict".into(),
        },
        _ => ack_ok(),
    });

    let tok = "a".repeat(64);
    let cases: Vec<(&[&str], bool)> = vec![
        (&["orchestrate", "list"], true),
        (&["orchestrate", "show", "r1"], true),
        (&["orchestrate", "pause", "r1"], true),
        (&["orchestrate", "resume", "r1"], false), // 409 error
        (&["orchestrate", "cancel", "r1"], true),
        (&["orchestrate", "rotate", "r1"], true),
        (&["orchestrate", "handoff", "r1"], true),
        (
            &[
                "orchestrate",
                "propose-plan",
                "r1",
                "--json",
                r#"{"milestones":[],"proposed_ratchets":[]}"#,
            ],
            true,
        ),
        (&["orchestrate", "approve-plan", "r1", "--approve"], true),
        (
            &["orchestrate", "approve-ratchet", "r1", "pr-1", "--approve"],
            true,
        ),
        (
            &[
                "orchestrate",
                "audit",
                "r1",
                "ms-1",
                "--layer",
                "spec_conformance",
                "--approved",
                "true",
                "--summary",
                "ok",
            ],
            true,
        ),
        (
            &[
                "orchestrate",
                "adjudicate",
                "r1",
                "ms-1",
                "1",
                "spec_conformance",
                "0",
                "--accept",
            ],
            true,
        ),
        (
            &["orchestrate", "bus", "post", "r1", "--content", "hi"],
            true,
        ),
        (&["orchestrate", "bus", "read", "r1"], true),
        (&["orchestrate", "bus", "ack", "r1", "1"], true),
        (
            &[
                "goal",
                "--project",
                "p1",
                "--objective",
                "x",
                "--criterion",
                "clean_git_status",
            ],
            false, // 400 error
        ),
        (&["inbox", "ack", "inb-1"], false), // 403 error
        (
            &["task", "create", "--project", "p1", "--title", "t"],
            true,
        ),
        (&["worker", "list", "--project", "p1"], true),
        (
            &["bb", "get", "--project", "p1", "--key", "k1"],
            true,
        ),
    ];

    for (args, expect_ok) in &cases {
        let out = server.run(args, &[("SWARMOO_WORKER_TOKEN", tok.as_str())]);
        assert_eq!(
            out.status.success(),
            *expect_ok,
            "unexpected exit status for {args:?}: status={:?} stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !expect_ok {
            let parsed: Value = serde_json::from_slice(&out.stdout).expect("JSON error stdout");
            assert!(
                parsed.get("Error").and_then(|e| e.get("code")).is_some(),
                "expected Error.code JSON for {args:?}, got {parsed}"
            );
        }
    }

    let frames = server.take_captured();
    assert_eq!(frames.len(), cases.len());
    for (idx, frame) in frames.iter().enumerate() {
        assert_eq!(
            frame.worker_token.as_deref(),
            Some(tok.as_str()),
            "frame {idx} ({:?}) missing SWARMOO_WORKER_TOKEN",
            cases[idx].0
        );
    }

    // Without SWARMOO_WORKER_TOKEN (or when empty), envelope worker_token is None.
    assert!(server.run(&["orchestrate", "list"], &[]).status.success());
    assert!(
        server
            .run(&["orchestrate", "list"], &[("SWARMOO_WORKER_TOKEN", "")])
            .status
            .success()
    );
    let unset_frames = server.take_captured();
    assert_eq!(unset_frames.len(), 2);
    assert!(unset_frames.iter().all(|f| f.worker_token.is_none()));
}

#[test]
fn criterion_shorthands_parse_cleanly() {
    let server = FakeIpcServer::start(|_| ack_ok());
    let out = server.run(
        &[
            "goal",
            "--project",
            "p1",
            "--objective",
            "Verify shorthands",
            "--criterion",
            "ratchet:cargo-test",
            "--criterion",
            "file_exists:README.md",
            "--criterion",
            "clean_git_status",
            "--criterion",
            "bb:spec/v1@v3",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frames = server.take_captured();
    match &frames[0].req {
        IpcRequest::OrchestrationStart(spec) => {
            assert_eq!(
                spec.criteria,
                vec![
                    CompletionCriterion::RatchetPass {
                        ratchet_id: "cargo-test".into(),
                    },
                    CompletionCriterion::FileExists {
                        path: "README.md".into(),
                    },
                    CompletionCriterion::CleanGitStatus,
                    CompletionCriterion::BlackboardKeyPresent {
                        key: "spec/v1".into(),
                        min_version: Some(3),
                    },
                ]
            );
        }
        other => panic!("unexpected req: {other:?}"),
    }
}

struct DaemonGuard {
    home: PathBuf,
    child: Option<Child>,
}

impl DaemonGuard {
    fn start(home: &std::path::Path) -> Self {
        // Isolate PATH and HOME so the daemon never spawns host CLIs with real credentials.
        let empty_path = home.join("empty-bin");
        let fake_home = home.join("fake-home");
        fs::create_dir_all(&empty_path).unwrap();
        fs::create_dir_all(&fake_home).unwrap();
        let mut cmd = Command::new(bin());
        cmd.current_dir("/")
            .env("SWARMOO_HOME", home)
            .env("HOME", &fake_home)
            .env("PATH", &empty_path)
            .args(["daemon", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().unwrap();
        let sock = SwarmooPaths::from_home(home).ipc_socket();
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if sock.exists() {
                return Self {
                    home: home.to_path_buf(),
                    child: Some(child),
                };
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("daemon socket never appeared at {}", sock.display());
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = Command::new(bin())
            .env("SWARMOO_HOME", &self.home)
            .args(["daemon", "stop"])
            .output();
        if let Some(mut c) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[test]
fn real_daemon_cli_goal_lifecycle_bus_worker_filter_and_token_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let _guard = DaemonGuard::start(&home);
    let paths = SwarmooPaths::from_home(&home);

    // Seed a non-git project via real IPC so no worker CLI binary is needed.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let resp = IpcClient::request(
            &paths.ipc_socket(),
            &IpcRequest::ProjectUpsert(ProjectSpec {
                id: Some("proj-e2e".into()),
                name: "E2E CLI".into(),
                primary_repo_path: repo_dir.clone(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: JrpgTheme::Office,
                template_source: None,
                config_json: None,
                spawn_admin: false,
            }),
        )
        .await
        .unwrap();
        assert!(resp.is_ok(), "project upsert failed: {resp:?}");
    });

    let run = |args: &[&str], token: Option<&str>| -> Output {
        let mut cmd = Command::new(bin());
        cmd.current_dir("/")
            .env("SWARMOO_HOME", &home)
            .env_remove("SWARMOO_WORKER_TOKEN")
            .args(args);
        if let Some(t) = token {
            cmd.env("SWARMOO_WORKER_TOKEN", t);
        }
        cmd.output().unwrap()
    };

    let goal_out = run(
        &[
            "goal",
            "--project",
            "proj-e2e",
            "--objective",
            "Create marker file",
            "--criterion",
            "file:marker.txt",
        ],
        None,
    );
    assert!(
        goal_out.status.success(),
        "goal failed: stdout={} stderr={}",
        String::from_utf8_lossy(&goal_out.stdout),
        String::from_utf8_lossy(&goal_out.stderr)
    );
    let detail: Value = serde_json::from_slice(&goal_out.stdout).unwrap();
    let run_id = detail["summary"]["id"].as_str().unwrap().to_string();
    assert_eq!(detail["summary"]["strategy"], "teamwork");
    assert_eq!(detail["summary"]["entry_alias"], "goal");

    let list_out = run(
        &["orchestrate", "list", "--project", "proj-e2e", "--strategy", "goal"],
        None,
    );
    assert!(list_out.status.success());
    let list_val: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_val.as_array().unwrap().len(), 1);
    assert_eq!(list_val[0]["id"], run_id);

    let show_out = run(&["orchestrate", "show", &run_id], None);
    assert!(show_out.status.success());

    let post_out = run(
        &[
            "orchestrate",
            "bus",
            "post",
            &run_id,
            "--kind",
            "progress",
            "--content",
            "hello bus",
        ],
        None,
    );
    assert!(
        post_out.status.success(),
        "bus post failed: stdout={} stderr={}",
        String::from_utf8_lossy(&post_out.stdout),
        String::from_utf8_lossy(&post_out.stderr)
    );
    let msg: Value = serde_json::from_slice(&post_out.stdout).unwrap();
    let seq = msg["seq"].as_u64().unwrap().to_string();

    let read_out = run(&["orchestrate", "bus", "read", &run_id], None);
    assert!(read_out.status.success());
    let msgs: Value = serde_json::from_slice(&read_out.stdout).unwrap();
    assert_eq!(msgs.as_array().unwrap().len(), 1);

    let ack_out = run(&["orchestrate", "bus", "ack", &run_id, &seq], None);
    assert!(ack_out.status.success());

    let workers_out = run(
        &["worker", "list", "--orchestration-run-id", &run_id],
        None,
    );
    assert!(workers_out.status.success());
    let workers_val: Value = serde_json::from_slice(&workers_out.stdout).unwrap();
    assert!(workers_val.is_array());

    // Bogus worker token is forwarded and rejected by the real daemon with untrusted_audit_origin.
    let bad_tok_out = run(
        &[
            "orchestrate",
            "audit",
            &run_id,
            "ms-goal-1",
            "--layer",
            "spec_conformance",
            "--approved",
            "true",
            "--summary",
            "spoof",
        ],
        Some(&"f".repeat(64)),
    );
    assert!(!bad_tok_out.status.success());
    let err_val: Value = serde_json::from_slice(&bad_tok_out.stdout).unwrap();
    assert_eq!(err_val["Error"]["code"], "untrusted_audit_origin");

    let pause_out = run(
        &["orchestrate", "pause", &run_id, "--reason", "e2e pause check"],
        None,
    );
    assert!(
        pause_out.status.success(),
        "pause failed: stdout={} stderr={}",
        String::from_utf8_lossy(&pause_out.stdout),
        String::from_utf8_lossy(&pause_out.stderr)
    );
    let paused: Value = serde_json::from_slice(&pause_out.stdout).unwrap();
    assert_eq!(paused["summary"]["status"], "paused");

    let resume_out = run(&["orchestrate", "resume", &run_id], None);
    assert!(
        resume_out.status.success(),
        "resume failed: stdout={} stderr={}",
        String::from_utf8_lossy(&resume_out.stdout),
        String::from_utf8_lossy(&resume_out.stderr)
    );
    let resumed: Value = serde_json::from_slice(&resume_out.stdout).unwrap();
    assert_ne!(resumed["summary"]["status"], "paused");

    let cancel_out = run(&["orchestrate", "cancel", &run_id], None);
    assert!(
        cancel_out.status.success(),
        "cancel failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cancel_out.stdout),
        String::from_utf8_lossy(&cancel_out.stderr)
    );
    let cancelled: Value = serde_json::from_slice(&cancel_out.stdout).unwrap();
    assert_eq!(cancelled["summary"]["id"], run_id);
    assert_eq!(cancelled["summary"]["status"], "cancelled");

    let show_after = run(&["orchestrate", "show", &run_id], None);
    assert!(show_after.status.success());
    let shown: Value = serde_json::from_slice(&show_after.stdout).unwrap();
    assert_eq!(shown["summary"]["status"], "cancelled");
}
