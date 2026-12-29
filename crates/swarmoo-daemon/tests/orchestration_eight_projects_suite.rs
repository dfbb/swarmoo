use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent};
use swarmoo_core::orchestration::MilestoneSpec;
use swarmoo_core::{
    AuditLayer, CompletionCriterion, ConfigPatch, EngineKind, IpcRequest, IpcResponse, JrpgTheme,
    MilestoneExecutionMode, MilestoneStatus, OrchestrationConfig, OrchestrationRunDetail,
    OrchestrationRunStatus, OrchestrationStartSpec, OrchestrationStrategy,
    OrchestrationStrategyInput, PlanProposal, ProjectSpec, RatchetSpec, ReviewFinding,
    ReviewSeverity, RiskLane, SafetyMode, SchedulerConfig, SwarmBusKind, SwarmTaskSpec,
    TaskStatus,
};
use swarmoo_daemon::core::{DaemonCore, DaemonDeps, DaemonOptions};
use swarmoo_daemon::debug_api::DebugApiConfig;
use swarmoo_daemon::orchestrator::swarm::stall_monitor_tick;
use swarmoo_daemon::pty_backend::ScriptedPtyBackend;
use swarmoo_daemon::ratchet::NativeRatchetRunner;
use swarmoo_daemon::scheduler::StaticCliProbe;
use swarmoo_daemon::worker_runner::{
    SpawnedWorkerCall, WorkerBackend, WorkerExitStatus, WorkerFuture, WorkerHandle,
};
use swarmoo_quota::OsProbeEnv;
use swarmoo_tunnel::DefaultTunnelBackend;
use swarmoo_worktree::find_checkpoint_commit;
use tempfile::tempdir;
use tokio::sync::watch;

// ---------------------------------------------------------------------------
// Shared harness, git, Python verifier & scripted file-writing WorkerBackend
// ---------------------------------------------------------------------------

struct SpawnBehavior {
    session_id: String,
    hold: bool,
}

impl SpawnBehavior {
    fn done(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            hold: false,
        }
    }

    fn hold(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            hold: true,
        }
    }
}

#[derive(Default)]
struct ScriptedRepoState {
    calls: Vec<SpawnedWorkerCall>,
    gates: HashMap<String, watch::Sender<bool>>,
}

#[derive(Clone)]
struct ScriptedRepoWorkerBackend {
    state: Arc<Mutex<ScriptedRepoState>>,
    handler: Arc<dyn Fn(&SpawnedWorkerCall, usize) -> SpawnBehavior + Send + Sync>,
}

impl ScriptedRepoWorkerBackend {
    fn new(
        handler: impl Fn(&SpawnedWorkerCall, usize) -> SpawnBehavior + Send + Sync + 'static,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(ScriptedRepoState::default())),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> Vec<SpawnedWorkerCall> {
        self.state.lock().calls.clone()
    }

    fn release(&self, run_id: &str) {
        if let Some(gate) = self.state.lock().gates.remove(run_id) {
            let _ = gate.send(true);
        }
    }
}

struct ScriptedRepoHandle {
    session_id: Option<String>,
    gate: Option<watch::Receiver<bool>>,
    cancelled: Arc<AtomicBool>,
}

impl WorkerHandle for ScriptedRepoHandle {
    fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
        Box::pin(async move {
            if let Some(sid) = self.session_id.take() {
                return Some(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid,
                });
            }
            if let Some(mut gate) = self.gate.take() {
                let _ = gate.wait_for(|&released| released).await;
            }
            None
        })
    }

    fn cancel(&mut self) -> WorkerFuture<'_, std::io::Result<()>> {
        self.cancelled.store(true, Ordering::Release);
        self.gate.take();
        Box::pin(async { Ok(()) })
    }

    fn exit_status(&mut self) -> WorkerFuture<'_, std::io::Result<WorkerExitStatus>> {
        let cancelled = self.cancelled.load(Ordering::Acquire);
        Box::pin(async move {
            Ok(WorkerExitStatus {
                exit_code: Some(0),
                cancelled,
            })
        })
    }
}

impl WorkerBackend for ScriptedRepoWorkerBackend {
    fn spawn(
        &self,
        run_id: &str,
        engine: EngineKind,
        plan: WorkerLaunchPlan,
    ) -> WorkerFuture<'_, std::io::Result<Box<dyn WorkerHandle>>> {
        let call = SpawnedWorkerCall {
            run_id: run_id.to_string(),
            engine,
            plan,
            cancelled: false,
        };
        let idx = self.state.lock().calls.len();
        let behavior = (self.handler)(&call, idx);
        let gate = if behavior.hold {
            let (tx, rx) = watch::channel(false);
            self.state.lock().gates.insert(run_id.to_string(), tx);
            Some(rx)
        } else {
            None
        };
        self.state.lock().calls.push(call);
        Box::pin(async move {
            Ok(Box::new(ScriptedRepoHandle {
                session_id: Some(behavior.session_id),
                gate,
                cancelled: Arc::new(AtomicBool::new(false)),
            }) as Box<dyn WorkerHandle>)
        })
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write_rel(base: &Path, rel: &str, content: &str) {
    let path = base.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn init_py_repo(dir: &Path, files: &[(&str, &str)]) -> String {
    write_rel(dir, "src/__init__.py", "");
    write_rel(dir, "tests/__init__.py", "");
    for (rel, body) in files {
        write_rel(dir, rel, body);
    }
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "init headless project"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn py_unittest_ratchet(id: &str, target: Option<&str>) -> RatchetSpec {
    let mut args = vec!["-B".to_string(), "-m".to_string(), "unittest".to_string()];
    if let Some(module) = target {
        args.push(module.to_string());
    } else {
        args.extend(["discover", "-s", "tests"].into_iter().map(String::from));
    }
    args.push("-v".to_string());
    RatchetSpec {
        id: id.to_string(),
        command: "python3".to_string(),
        args,
        timeout_secs: 30,
        working_subdir: None,
    }
}

fn env_val(call: &SpawnedWorkerCall, key: &str) -> Option<String> {
    call.plan
        .env
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

fn find_worker_token(call: &SpawnedWorkerCall) -> String {
    env_val(call, "SWARMOO_WORKER_TOKEN").expect("missing SWARMOO_WORKER_TOKEN")
}

fn read_hot_context(call: &SpawnedWorkerCall) -> String {
    let path = env_val(call, "SWARMOO_HOT_CONTEXT").expect("missing SWARMOO_HOT_CONTEXT");
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read hot context at {path}: {e}"))
}

async fn start_real_ratchet_core(
    home: &Path,
    engines: impl IntoIterator<Item = EngineKind>,
    backend: ScriptedRepoWorkerBackend,
) -> Arc<DaemonCore> {
    let (shutdown_tx, _rx) = watch::channel(false);
    let core = DaemonCore::init(
        swarmoo_core::SwarmooPaths::from_home(home.to_path_buf()),
        DaemonDeps {
            pty_backend: Arc::new(ScriptedPtyBackend::new()),
            worker_backend: Arc::new(backend),
            ratchet_runner: Arc::new(NativeRatchetRunner),
            cli_probe: Arc::new(StaticCliProbe::new(engines)),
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
    let _ = core
        .handle_request(IpcRequest::ConfigUpdate(ConfigPatch {
            scheduler: Some(SchedulerConfig {
                max_concurrent_workers: 4,
                maintenance_interval_secs: 3,
                default_ratchet_timeout_secs: 60,
            }),
            ..Default::default()
        }))
        .await;
    core
}

async fn setup_project(core: &Arc<DaemonCore>, id: &str, repo: &Path) -> String {
    match core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some(id.into()),
            name: id.into(),
            primary_repo_path: repo.to_path_buf(),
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
    }
}

async fn start_orch(core: &Arc<DaemonCore>, spec: OrchestrationStartSpec) -> OrchestrationRunDetail {
    match core
        .handle_request(IpcRequest::OrchestrationStart(spec))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    }
}

async fn get_orch(core: &Arc<DaemonCore>, run_id: &str) -> OrchestrationRunDetail {
    match core
        .handle_request(IpcRequest::OrchestrationGet {
            run_id: run_id.to_string(),
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    }
}

fn call_prompt(call: &SpawnedWorkerCall) -> &str {
    call.plan.args.last().map(String::as_str).unwrap_or("")
}

async fn wait_for_spawn_matching(
    core: &Arc<DaemonCore>,
    backend: &ScriptedRepoWorkerBackend,
    label: &str,
    pred: impl Fn(&SpawnedWorkerCall) -> bool,
) -> SpawnedWorkerCall {
    for _ in 0..400 {
        core.dispatch_scheduler(core.now_utc_ts()).await;
        if let Some(found) = backend.calls().into_iter().find(|c| pred(c)) {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let seen: Vec<String> = backend
        .calls()
        .iter()
        .map(|c| {
            format!(
                "{} task={:?} ms={:?} prompt={:?}",
                c.run_id,
                env_val(c, "SWARMOO_TASK_ID"),
                env_val(c, "SWARMOO_MILESTONE_ID"),
                call_prompt(c).chars().take(80).collect::<String>()
            )
        })
        .collect();
    panic!("timed out waiting for worker '{label}'; seen={seen:?}");
}

async fn wait_for_status(
    core: &Arc<DaemonCore>,
    run_id: &str,
    expected: OrchestrationRunStatus,
) -> OrchestrationRunDetail {
    for _ in 0..500 {
        core.dispatch_scheduler(core.now_utc_ts()).await;
        let detail = get_orch(core, run_id).await;
        if detail.summary.status == expected {
            return detail;
        }
        assert!(
            !detail.summary.status.is_terminal() || detail.summary.status == expected,
            "run {run_id} hit unexpected terminal status {:?} (expected {expected:?})",
            detail.summary.status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let detail = get_orch(core, run_id).await;
    panic!(
        "run {run_id} did not reach {expected:?}; last={:?} ms={:?}",
        detail.summary.status,
        detail
            .milestones
            .iter()
            .map(|m| (&m.id, m.status))
            .collect::<Vec<_>>()
    );
}

async fn wait_for_boost_phase(core: &Arc<DaemonCore>, run_id: &str, expected: &str) {
    for _ in 0..400 {
        core.dispatch_scheduler(core.now_utc_ts()).await;
        let detail = get_orch(core, run_id).await;
        let phase = detail
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("boost_phase"))
            .and_then(|v| v.as_str());
        if phase == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("boost run {run_id} did not enter phase '{expected}'");
}

async fn wait_for_milestone_status(
    core: &Arc<DaemonCore>,
    run_id: &str,
    ms_id: &str,
    expected: MilestoneStatus,
) {
    for _ in 0..400 {
        core.dispatch_scheduler(core.now_utc_ts()).await;
        if let Some(m) = core
            .store()
            .get_orchestration_milestone(run_id, ms_id)
            .unwrap()
            && m.status == expected
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("milestone {run_id}/{ms_id} did not reach {expected:?}");
}

async fn submit_audit_ok(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_scope: &str,
    layer: AuditLayer,
    token: &str,
    summary: &str,
    winner_candidate: Option<&str>,
) {
    let resp = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.to_string(),
                milestone_scope: milestone_scope.to_string(),
                layer,
                approved: true,
                summary: summary.to_string(),
                findings: vec![],
                winner_candidate: winner_candidate.map(str::to_string),
            },
            Some(token),
        )
        .await;
    assert!(
        matches!(resp, IpcResponse::AuditVerdict(ref v) if v.approved),
        "expected approved AuditVerdict for {milestone_scope}/{layer:?}, got {resp:?}"
    );
}

async fn submit_audit_blocker(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_scope: &str,
    layer: AuditLayer,
    token: &str,
    file: &str,
    summary: &str,
    rationale: &str,
) {
    let resp = core
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.to_string(),
                milestone_scope: milestone_scope.to_string(),
                layer,
                approved: false,
                summary: summary.to_string(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some(file.to_string()),
                    line: Some(1),
                    rationale: rationale.to_string(),
                    adjudication: None,
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(token),
        )
        .await;
    assert!(
        matches!(resp, IpcResponse::AuditVerdict(ref v) if !v.approved),
        "expected rejected AuditVerdict for {milestone_scope}/{layer:?}, got {resp:?}"
    );
}

fn verify_python_on_branch(repo: &Path, branch: &str, checks: &[&[&str]]) {
    let tmp = tempdir().unwrap();
    let chk = tmp.path().join("landed");
    git(
        repo,
        &["worktree", "add", "--detach", chk.to_str().unwrap(), branch],
    );
    let mut results = Vec::new();
    for args in checks {
        let out = Command::new("python3")
            .arg("-B")
            .args(*args)
            .current_dir(&chk)
            .output()
            .unwrap();
        results.push((*args, out));
    }
    let _ = Command::new("git")
        .args(["worktree", "remove", "--force", chk.to_str().unwrap()])
        .current_dir(repo)
        .output();
    for (args, out) in results {
        assert!(
            out.status.success(),
            "python3 -B {args:?} failed on branch {branch}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn is_distiller(call: &SpawnedWorkerCall) -> bool {
    call.run_id.starts_with("dist-")
        || env_val(call, "SWARMOO_TASK_ID")
            .is_some_and(|t| t.contains(":distill"))
        || call_prompt(call).contains("Distill")
}

// ---------------------------------------------------------------------------
// 1. Boost #1 — SemVer 2.0.0 Parser & Precedence Comparator
// ---------------------------------------------------------------------------

#[tokio::test]
async fn boost_p1_semver_parser() {
    const TEST_SEMVER: &str = r#"import unittest
from src.semver import parse, compare

class TestSemver(unittest.TestCase):
    def test_parse_core(self):
        self.assertEqual(parse("1.2.3"), (1, 2, 3, (), ()))
        self.assertEqual(parse("2.0.0-rc.1+build.42"), (2, 0, 0, ("rc", "1"), ("build", "42")))

    def test_compare_core(self):
        self.assertLess(compare("1.0.0", "1.0.1"), 0)
        self.assertLess(compare("1.0.0-alpha", "1.0.0"), 0)
        self.assertEqual(compare("1.0.0+build.1", "1.0.0+build.2"), 0)

    def test_invalid_rejected(self):
        with self.assertRaises(ValueError):
            parse("01.2.3")
        with self.assertRaises(ValueError):
            parse("1.2")

if __name__ == "__main__":
    unittest.main()
"#;
    // Round 1 passes baseline tests, but compares pre-release identifiers lexicographically
    // ("alpha.10" < "alpha.2" bug) so Challenger catches a real SemVer 2.0.0 §11.4.1 BLOCKER.
    const SEMVER_ROUND1: &str = r#"import re

_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)

def parse(version: str):
    m = _RE.match(version)
    if not m:
        raise ValueError(f"invalid semver: {version}")
    major, minor, patch = int(m.group(1)), int(m.group(2)), int(m.group(3))
    pre = tuple(m.group(4).split(".")) if m.group(4) else ()
    build = tuple(m.group(5).split(".")) if m.group(5) else ()
    return (major, minor, patch, pre, build)

def compare(a: str, b: str) -> int:
    pa, pb = parse(a), parse(b)
    if pa[:3] != pb[:3]:
        return -1 if pa[:3] < pb[:3] else 1
    pre_a, pre_b = pa[3], pb[3]
    if pre_a == pre_b:
        return 0
    if not pre_a:
        return 1
    if not pre_b:
        return -1
    return -1 if pre_a < pre_b else 1
"#;
    const SEMVER_ROUND2: &str = r#"import re

_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)

def parse(version: str):
    m = _RE.match(version)
    if not m:
        raise ValueError(f"invalid semver: {version}")
    major, minor, patch = int(m.group(1)), int(m.group(2)), int(m.group(3))
    pre = tuple(m.group(4).split(".")) if m.group(4) else ()
    build = tuple(m.group(5).split(".")) if m.group(5) else ()
    return (major, minor, patch, pre, build)

def _cmp_ident(x: str, y: str) -> int:
    if x == y:
        return 0
    xn, yn = x.isdigit(), y.isdigit()
    if xn and yn:
        return -1 if int(x) < int(y) else 1
    if xn != yn:
        return -1 if xn else 1
    return -1 if x < y else 1

def compare(a: str, b: str) -> int:
    pa, pb = parse(a), parse(b)
    if pa[:3] != pb[:3]:
        return -1 if pa[:3] < pb[:3] else 1
    pre_a, pre_b = pa[3], pb[3]
    if pre_a == pre_b:
        return 0
    if not pre_a:
        return 1
    if not pre_b:
        return -1
    for ia, ib in zip(pre_a, pre_b):
        c = _cmp_ident(ia, ib)
        if c != 0:
            return c
    return -1 if len(pre_a) < len(pre_b) else 1
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_semver.py", TEST_SEMVER)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        let p = call_prompt(call);
        if p.contains("Challenge Boost run") {
            let sid = if p.contains("round 1") { "chal-r1" } else { "chal-r2" };
            SpawnBehavior::hold(sid)
        } else if p.contains("round 2 improvement") {
            write_rel(&call.plan.cwd, "src/semver.py", SEMVER_ROUND2);
            SpawnBehavior::done("author-semver")
        } else if p.contains("Boost objective (round 1):") {
            write_rel(&call.plan.cwd, "src/semver.py", SEMVER_ROUND1);
            SpawnBehavior::done("author-semver")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p1-semver", repo.path()).await;

    let detail = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Boost,
            objective: "Implement SemVer 2.0.0 parser and precedence comparator".into(),
            constraints: vec!["stdlib only".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![py_unittest_ratchet("semver-unittest", None)],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_rounds: 3,
                plateau_limit: 3,
                write_allowlist: vec!["src/**".into()],
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = detail.summary.id.clone();

    wait_for_boost_phase(&core, &run_id, "challenging").await;
    let chal1 = wait_for_spawn_matching(&core, &backend, "chal-r1", |c| {
        call_prompt(c).contains("Challenge Boost run") && call_prompt(c).contains("round 1")
    })
    .await;
    assert_eq!(chal1.engine, EngineKind::Codex);
    submit_audit_blocker(
        &core,
        &run_id,
        "__boost__",
        AuditLayer::Challenge,
        &find_worker_token(&chal1),
        "src/semver.py",
        "pre-release numeric ordering defect",
        "1.0.0-alpha.2 must precede 1.0.0-alpha.10 per SemVer 2.0.0 §11.4.1",
    )
    .await;
    backend.release(&chal1.run_id);

    let after_r1 = wait_for_spawn_matching(&core, &backend, "chal-r2", |c| {
        call_prompt(c).contains("Challenge Boost run") && call_prompt(c).contains("round 2")
    })
    .await;
    let mid = get_orch(&core, &run_id).await;
    assert_eq!(mid.summary.current_round, 2);
    assert!(mid.best_verified_commit_sha.is_some());

    submit_audit_ok(
        &core,
        &run_id,
        "__boost__",
        AuditLayer::Challenge,
        &find_worker_token(&after_r1),
        "numeric and alphanumeric pre-release precedence fixed",
        None,
    )
    .await;
    backend.release(&after_r1.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert!(done.best_verified_commit_sha.is_some());
    let branch = done.summary.branch.clone().unwrap();
    let int_wt = core.paths().worktree_dir(&pid, &format!("orch-{run_id}"));
    assert!(
        find_checkpoint_commit(&int_wt, &run_id, "__boost__", 10)
            .unwrap()
            .is_some(),
        "expected Swarmoo-Checkpoint trailer on boost integration branch"
    );

    verify_python_on_branch(
        repo.path(),
        &branch,
        &[
            &["-m", "unittest", "discover", "-s", "tests", "-v"],
            &[
                "-c",
                "from src.semver import compare; assert compare('1.0.0-alpha.2', '1.0.0-alpha.10') < 0; assert compare('1.0.0-alpha.1', '1.0.0-alpha.beta') < 0; assert compare('1.0.0-alpha', '1.0.0-alpha.1') < 0",
            ],
        ],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 2. Boost #2 — Token-Bucket Rate Limiter (Multi-Candidate Exploration)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn boost_p2_rate_limiter_multi_candidate() {
    const TEST_LIMITER: &str = r#"import unittest
from src.limiter import TokenBucket

class TestLimiter(unittest.TestCase):
    def test_refill_and_consume(self):
        b = TokenBucket(capacity=4, refill_rate=2.0, now=0.0)
        self.assertTrue(b.allow(3, now=0.0))
        self.assertFalse(b.allow(2, now=0.0))
        self.assertTrue(b.allow(2, now=0.5))

    def test_burst_cap(self):
        b = TokenBucket(capacity=3, refill_rate=10.0, now=0.0)
        self.assertTrue(b.allow(3, now=100.0))
        self.assertFalse(b.allow(1, now=100.0))

if __name__ == "__main__":
    unittest.main()
"#;
    const LIMITER_CAND1: &str = r#"class TokenBucket:
    strategy_tag = "naive"

    def __init__(self, capacity: int, refill_rate: float, now: float = 0.0):
        self.capacity = float(capacity)
        self.refill_rate = float(refill_rate)
        self.tokens = float(capacity)
        self.last = float(now)

    def allow(self, cost: int = 1, now: float = 0.0) -> bool:
        elapsed = now - self.last
        self.tokens = min(self.capacity, self.tokens + elapsed * self.refill_rate)
        self.last = now
        if self.tokens >= cost:
            self.tokens -= cost
            return True
        return False
"#;
    const LIMITER_CAND2: &str = r#"class TokenBucket:
    strategy_tag = "clamped_monotonic"

    def __init__(self, capacity: int, refill_rate: float, now: float = 0.0):
        if capacity <= 0 or refill_rate < 0:
            raise ValueError("invalid bucket parameters")
        self.capacity = float(capacity)
        self.refill_rate = float(refill_rate)
        self.tokens = float(capacity)
        self.last = float(now)

    def allow(self, cost: int = 1, now: float = 0.0) -> bool:
        if cost < 0:
            raise ValueError("negative cost")
        elapsed = max(0.0, now - self.last)
        self.tokens = min(self.capacity, self.tokens + elapsed * self.refill_rate)
        self.last = max(self.last, now)
        if self.tokens >= cost:
            self.tokens -= cost
            return True
        return False
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_limiter.py", TEST_LIMITER)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        let p = call_prompt(call);
        if p.contains("Exploration candidate cand-1") {
            write_rel(&call.plan.cwd, "src/limiter.py", LIMITER_CAND1);
            SpawnBehavior::done("cand1-sid")
        } else if p.contains("Exploration candidate cand-2") {
            write_rel(&call.plan.cwd, "src/limiter.py", LIMITER_CAND2);
            SpawnBehavior::done("cand2-sid")
        } else if p.contains("Exploration judging") {
            SpawnBehavior::hold("judge-sid")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p2-limiter", repo.path()).await;

    let detail = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Boost,
            objective: "Implement token-bucket rate limiter".into(),
            constraints: vec!["stdlib only".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![py_unittest_ratchet("limiter-unittest", None)],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                explore_candidates: 2,
                max_rounds: 2,
                write_allowlist: vec!["src/**".into()],
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = detail.summary.id.clone();

    let c1 = wait_for_spawn_matching(&core, &backend, "cand-1", |c| {
        call_prompt(c).contains("Exploration candidate cand-1")
    })
    .await;
    let c2 = wait_for_spawn_matching(&core, &backend, "cand-2", |c| {
        call_prompt(c).contains("Exploration candidate cand-2")
    })
    .await;
    assert_ne!(c1.plan.cwd, c2.plan.cwd);

    wait_for_boost_phase(&core, &run_id, "challenging").await;
    let judge = wait_for_spawn_matching(&core, &backend, "judge", |c| {
        call_prompt(c).contains("Exploration judging")
    })
    .await;
    assert!(call_prompt(&judge).contains("l1_passed=Some(true)"));

    submit_audit_ok(
        &core,
        &run_id,
        "__boost__",
        AuditLayer::Challenge,
        &find_worker_token(&judge),
        "cand-2 clamps clock skew and validates parameters",
        Some("cand-2"),
    )
    .await;
    backend.release(&judge.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert!(done.best_verified_commit_sha.is_some());
    assert!(!c1.plan.cwd.exists(), "cand-1 worktree must be torn down");
    assert!(!c2.plan.cwd.exists(), "cand-2 worktree must be torn down");

    let branch = done.summary.branch.clone().unwrap();
    let int_wt = core.paths().worktree_dir(&pid, &format!("orch-{run_id}"));
    assert!(
        find_checkpoint_commit(&int_wt, &run_id, "__boost__", 10)
            .unwrap()
            .is_some()
    );
    verify_python_on_branch(
        repo.path(),
        &branch,
        &[
            &["-m", "unittest", "discover", "-s", "tests", "-v"],
            &[
                "-c",
                "from src.limiter import TokenBucket; b = TokenBucket(5, 1.0, now=10.0); assert b.strategy_tag == 'clamped_monotonic'; assert b.allow(5, now=10.0); assert not b.allow(1, now=5.0); assert b.tokens == 0.0",
            ],
        ],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 3. Swarm #1 — CSV Toolkit (4-task Diamond DAG + Bus + Standard Review Gate)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn swarm_p3_csvkit_dag() {
    const TEST_CSVKIT: &str = r#"import json
import unittest

class TestParser(unittest.TestCase):
    def test_parse_rows(self):
        from src.parser import parse_csv
        rows = parse_csv("name,dept,salary\nAda,eng,120\nBob,sales,90\n")
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["name"], "Ada")

class TestFilter(unittest.TestCase):
    def test_filter_eq(self):
        from src.filter import filter_rows
        rows = [{"dept": "eng", "salary": "120"}, {"dept": "sales", "salary": "90"}]
        self.assertEqual(len(filter_rows(rows, "dept", "eng")), 1)

class TestAggregator(unittest.TestCase):
    def test_sum_column(self):
        from src.aggregator import sum_column
        rows = [{"salary": "120"}, {"salary": "80"}]
        self.assertEqual(sum_column(rows, "salary"), 200.0)

class TestCli(unittest.TestCase):
    def test_run_pipeline(self):
        from src.cli import summarize_csv
        out = json.loads(summarize_csv("dept,salary\neng,120\neng,80\nsales,90\n", "dept", "eng", "salary"))
        self.assertEqual(out, {"count": 2, "sum": 200.0})

if __name__ == "__main__":
    unittest.main()
"#;
    const CSV_PARSER: &str = r#"import csv
import io

def parse_csv(text: str):
    return list(csv.DictReader(io.StringIO(text)))
"#;
    const CSV_FILTER: &str = r#"def filter_rows(rows, column: str, value: str):
    return [r for r in rows if r.get(column) == value]
"#;
    const CSV_AGG: &str = r#"def sum_column(rows, column: str) -> float:
    return sum(float(r[column]) for r in rows)
"#;
    const CSV_CLI: &str = r#"import json
from src.parser import parse_csv
from src.filter import filter_rows
from src.aggregator import sum_column

def summarize_csv(text: str, filter_col: str, filter_val: str, sum_col: str) -> str:
    rows = filter_rows(parse_csv(text), filter_col, filter_val)
    return json.dumps({"count": len(rows), "sum": sum_column(rows, sum_col)}, sort_keys=True)
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_csvkit.py", TEST_CSVKIT)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        let tid = env_val(call, "SWARMOO_TASK_ID").unwrap_or_default();
        if tid.ends_with(":review") {
            SpawnBehavior::hold(format!("rev-{}", call.run_id))
        } else if tid.ends_with(":t1") {
            write_rel(&call.plan.cwd, "src/parser.py", CSV_PARSER);
            SpawnBehavior::done("csv-t1")
        } else if tid.ends_with(":t2") {
            write_rel(&call.plan.cwd, "src/filter.py", CSV_FILTER);
            SpawnBehavior::hold("csv-t2")
        } else if tid.ends_with(":t3") {
            write_rel(&call.plan.cwd, "src/aggregator.py", CSV_AGG);
            SpawnBehavior::hold("csv-t3")
        } else if tid.ends_with(":t4") {
            write_rel(&call.plan.cwd, "src/cli.py", CSV_CLI);
            SpawnBehavior::done("csv-t4")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p3-csvkit", repo.path()).await;

    let detail = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "Build headless CSV toolkit via diamond DAG".into(),
            constraints: vec!["stdlib only".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![
                py_unittest_ratchet("ledger-store", Some("tests.test_ledger.TestStore")),
                py_unittest_ratchet("ledger-all", None),
            ],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "t1".into(),
                    title: "CSV parser".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/parser.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("csv-t1", Some("tests.test_csvkit.TestParser"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t2".into(),
                    title: "CSV filter".into(),
                    description: String::new(),
                    deps: vec!["t1".into()],
                    scope: None,
                    write_allowlist: vec!["src/filter.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("csv-t2", Some("tests.test_csvkit.TestFilter"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t3".into(),
                    title: "CSV aggregator".into(),
                    description: String::new(),
                    deps: vec!["t1".into()],
                    scope: None,
                    write_allowlist: vec!["src/aggregator.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("csv-t3", Some("tests.test_csvkit.TestAggregator"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t4".into(),
                    title: "CSV CLI pipeline".into(),
                    description: String::new(),
                    deps: vec!["t2".into(), "t3".into()],
                    scope: None,
                    write_allowlist: vec!["src/cli.py".into()],
                    lane: RiskLane::Standard,
                    ratchets: vec![py_unittest_ratchet("csv-all", None)],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig {
                max_parallel_workers: 2,
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = detail.summary.id.clone();

    let t2 = wait_for_spawn_matching(&core, &backend, "t2", |c| {
        env_val(c, "SWARMOO_TASK_ID").is_some_and(|t| t.ends_with(":t2"))
    })
    .await;
    let t3 = wait_for_spawn_matching(&core, &backend, "t3", |c| {
        env_val(c, "SWARMOO_TASK_ID").is_some_and(|t| t.ends_with(":t3"))
    })
    .await;
    assert_ne!(t2.plan.cwd, t3.plan.cwd, "disjoint diamond tasks must run in parallel worktrees");

    // Both parallel workers post progress updates using their SWARMOO_WORKER_TOKEN.
    for (call, msg) in [(&t2, "filter module ready"), (&t3, "aggregator module ready")] {
        let resp = core
            .handle_request_with_token(
                IpcRequest::SwarmBusPost {
                    run_id: run_id.clone(),
                    channel: None,
                    kind: SwarmBusKind::Progress,
                    content: msg.into(),
                    mentions: vec![],
                    reply_to_seq: None,
                    requires_ack: Some(false),
                },
                Some(&find_worker_token(call)),
            )
            .await;
        assert!(matches!(resp, IpcResponse::SwarmBusMessage(ref m) if m.sender_id == call.run_id));
    }
    backend.release(&t2.run_id);
    backend.release(&t3.run_id);

    // t4 (Standard lane) must pause in Reviewing for clean-room review before merging.
    let rev = wait_for_spawn_matching(&core, &backend, "t4-review", |c| {
        env_val(c, "SWARMOO_TASK_ID").is_some_and(|t| t.ends_with(":t4:review"))
    })
    .await;
    let t4_rec = core
        .store()
        .get_task(&format!("{run_id}:t4"))
        .unwrap()
        .unwrap();
    assert_eq!(t4_rec.status, TaskStatus::Reviewing);

    submit_audit_ok(
        &core,
        &run_id,
        "t4",
        AuditLayer::SpecConformance,
        &find_worker_token(&rev),
        "pipeline matches spec",
        None,
    )
    .await;
    backend.release(&rev.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    let bus = match core
        .handle_request(IpcRequest::SwarmBusRead {
            run_id: run_id.clone(),
            channel: None,
            since_seq: None,
            limit: Some(20),
            mention_target: None,
        })
        .await
    {
        IpcResponse::SwarmBusMessages(msgs) => msgs,
        other => panic!("expected SwarmBusMessages, got {other:?}"),
    };
    let senders: HashSet<_> = bus.iter().map(|m| m.sender_id.as_str()).collect();
    assert!(senders.contains(t2.run_id.as_str()));
    assert!(senders.contains(t3.run_id.as_str()));

    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[
            &["-m", "unittest", "discover", "-s", "tests", "-v"],
            &[
                "-c",
                "import json; from src.cli import summarize_csv; assert json.loads(summarize_csv('k,v\\na,1\\na,2\\nb,9\\n','k','a','v')) == {'count':2,'sum':3.0}",
            ],
        ],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Swarm #2 — Append-Only WAL KV Store (Fast+Standard, Bus Ack, Stall Tick)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn swarm_p4_kvwal_dag_and_recovery() {
    const TEST_KVWAL: &str = r#"import os
import tempfile
import unittest

class TestCodec(unittest.TestCase):
    def test_roundtrip(self):
        from src.codec import encode_record, decode_record
        raw = encode_record("set", "alpha", "123")
        self.assertEqual(decode_record(raw), ("set", "alpha", "123"))

class TestWal(unittest.TestCase):
    def test_append_and_replay(self):
        from src.wal import WalStore
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "db.wal")
            w = WalStore(p)
            w.set("k1", "v1")
            w.set("k2", "v2")
            w.delete("k1")
            w2 = WalStore(p)
            self.assertEqual(w2.replay(), {"k2": "v2"})

class TestCompactor(unittest.TestCase):
    def test_compact_shrinks_log(self):
        from src.wal import WalStore
        from src.compactor import compact_wal
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "db.wal")
            w = WalStore(p)
            for i in range(10):
                w.set("hot", str(i))
            kept = compact_wal(p)
            self.assertEqual(kept, 1)
            self.assertEqual(WalStore(p).replay(), {"hot": "9"})

class TestCli(unittest.TestCase):
    def test_cli_flow(self):
        from src.cli import run_ops
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "db.wal")
            state = run_ops(p, [("set", "a", "1"), ("set", "a", "2"), ("compact", "", "")])
            self.assertEqual(state, {"a": "2"})

if __name__ == "__main__":
    unittest.main()
"#;
    const WAL_CODEC: &str = r#"import json
import zlib

def encode_record(op: str, key: str, value: str = "") -> str:
    payload = json.dumps({"op": op, "key": key, "value": value}, separators=(",", ":"), sort_keys=True)
    crc = zlib.crc32(payload.encode("utf-8")) & 0xFFFFFFFF
    return f"{crc:08x}\t{payload}\n"

def decode_record(line: str):
    crc_hex, payload = line.rstrip("\n").split("\t", 1)
    actual = zlib.crc32(payload.encode("utf-8")) & 0xFFFFFFFF
    if int(crc_hex, 16) != actual:
        raise ValueError("wal crc mismatch")
    rec = json.loads(payload)
    return (rec["op"], rec["key"], rec["value"])
"#;
    const WAL_STORE: &str = r#"import os
from src.codec import encode_record, decode_record

class WalStore:
    def __init__(self, path: str):
        self.path = path

    def _append(self, op: str, key: str, value: str = ""):
        with open(self.path, "a", encoding="utf-8") as fh:
            fh.write(encode_record(op, key, value))

    def set(self, key: str, value: str):
        self._append("set", key, value)

    def delete(self, key: str):
        self._append("del", key, "")

    def replay(self):
        state = {}
        if not os.path.exists(self.path):
            return state
        with open(self.path, "r", encoding="utf-8") as fh:
            for line in fh:
                if not line.strip():
                    continue
                op, key, val = decode_record(line)
                if op == "set":
                    state[key] = val
                elif op == "del":
                    state.pop(key, None)
        return state
"#;
    const WAL_COMPACTOR: &str = r#"from src.codec import encode_record
from src.wal import WalStore

def compact_wal(path: str) -> int:
    state = WalStore(path).replay()
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        for key in sorted(state):
            fh.write(encode_record("set", key, state[key]))
    import os
    os.replace(tmp, path)
    return len(state)
"#;
    const WAL_CLI: &str = r#"from src.wal import WalStore
from src.compactor import compact_wal

def run_ops(path: str, ops):
    store = WalStore(path)
    for op, key, val in ops:
        if op == "set":
            store.set(key, val)
        elif op == "del":
            store.delete(key)
        elif op == "compact":
            compact_wal(path)
    return store.replay()
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_kvwal.py", TEST_KVWAL)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        let tid = env_val(call, "SWARMOO_TASK_ID").unwrap_or_default();
        if tid.ends_with(":review") {
            SpawnBehavior::hold(format!("rev-{}", call.run_id))
        } else if tid.ends_with(":t1") {
            write_rel(&call.plan.cwd, "src/codec.py", WAL_CODEC);
            SpawnBehavior::done("wal-t1")
        } else if tid.ends_with(":t2") {
            write_rel(&call.plan.cwd, "src/wal.py", WAL_STORE);
            if call_prompt(call).contains("Respond to pending Swarm Bus mentions") {
                SpawnBehavior::done("wal-t2")
            } else {
                SpawnBehavior::hold("wal-t2")
            }
        } else if tid.ends_with(":t3") {
            write_rel(&call.plan.cwd, "src/compactor.py", WAL_COMPACTOR);
            SpawnBehavior::done("wal-t3")
        } else if tid.ends_with(":t4") {
            write_rel(&call.plan.cwd, "src/cli.py", WAL_CLI);
            SpawnBehavior::done("wal-t4")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p4-kvwal", repo.path()).await;

    let detail = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Swarm,
            objective: "Build append-only WAL KV store with compaction".into(),
            constraints: vec!["stdlib only".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![
                py_unittest_ratchet("ledger-store", Some("tests.test_ledger.TestStore")),
                py_unittest_ratchet("ledger-all", None),
            ],
            milestones: vec![],
            swarm_tasks: vec![
                SwarmTaskSpec {
                    local_task_id: "t1".into(),
                    title: "CRC record codec".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/codec.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("wal-t1", Some("tests.test_kvwal.TestCodec"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t2".into(),
                    title: "WAL store".into(),
                    description: String::new(),
                    deps: vec!["t1".into()],
                    scope: None,
                    write_allowlist: vec!["src/wal.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("wal-t2", Some("tests.test_kvwal.TestWal"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t3".into(),
                    title: "WAL compactor".into(),
                    description: String::new(),
                    deps: vec!["t2".into()],
                    scope: None,
                    write_allowlist: vec!["src/compactor.py".into()],
                    lane: RiskLane::Standard,
                    ratchets: vec![py_unittest_ratchet("wal-t3", Some("tests.test_kvwal.TestCompactor"))],
                    criteria: vec![],
                },
                SwarmTaskSpec {
                    local_task_id: "t4".into(),
                    title: "WAL CLI".into(),
                    description: String::new(),
                    deps: vec!["t3".into()],
                    scope: None,
                    write_allowlist: vec!["src/cli.py".into()],
                    lane: RiskLane::Fast,
                    ratchets: vec![py_unittest_ratchet("wal-all", None)],
                    criteria: vec![],
                },
            ],
            config: OrchestrationConfig {
                max_parallel_workers: 2,
                mention_timeout_secs: 5,
                stall_nudge_cooldown_secs: 5,
                max_stall_nudges: 3,
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = detail.summary.id.clone();

    let t2 = wait_for_spawn_matching(&core, &backend, "t2", |c| {
        env_val(c, "SWARMOO_TASK_ID").is_some_and(|t| t.ends_with(":t2"))
    })
    .await;

    // Human posts directed mention -> stall monitor nudges -> worker reads & acks -> no repeat nudge.
    let mention = core
        .handle_request(IpcRequest::SwarmBusPost {
            run_id: run_id.clone(),
            channel: None,
            kind: SwarmBusKind::Challenge,
            content: "Confirm CRC framing before merging".into(),
            mentions: vec!["t2".into()],
            reply_to_seq: None,
            requires_ack: Some(true),
        })
        .await;
    let seq = match mention {
        IpcResponse::SwarmBusMessage(m) => m.seq,
        other => panic!("expected SwarmBusMessage, got {other:?}"),
    };
    let now = core.now_utc_ts();
    stall_monitor_tick(&core, now + 10).await;
    let fp = format!("{run_id}:unanswered_mention:{run_id}:t2:{seq}");
    let rec1 = core
        .store()
        .get_swarm_stall_record(&fp)
        .unwrap()
        .expect("expected unanswered_mention stall record");
    assert_eq!(rec1.stall_kind, "unanswered_mention");
    assert_eq!(rec1.nudge_count, 1);

    let t2_tok = find_worker_token(&t2);
    let seen = core
        .handle_request_with_token(
            IpcRequest::SwarmBusRead {
                run_id: run_id.clone(),
                channel: None,
                since_seq: None,
                limit: Some(10),
                mention_target: Some("t2".into()),
            },
            Some(&t2_tok),
        )
        .await;
    assert!(matches!(
        seen,
        IpcResponse::SwarmBusMessages(ref ms)
            if ms.len() == 2
                && ms.iter().any(|m| m.seq == seq && m.kind == SwarmBusKind::Challenge)
                && ms.iter().any(|m| m.kind == SwarmBusKind::StallAlert)
    ));
    let acked = core
        .handle_request_with_token(
            IpcRequest::SwarmBusAck {
                run_id: run_id.clone(),
                seq,
            },
            Some(&t2_tok),
        )
        .await;
    assert!(matches!(acked, IpcResponse::SwarmBusMessage(ref m) if m.acked_by.len() == 1));
    stall_monitor_tick(&core, now + 20).await;
    let rec2 = core.store().get_swarm_stall_record(&fp).unwrap().unwrap();
    assert_eq!(rec2.nudge_count, 1, "acked mention must not re-nudge");
    backend.release(&t2.run_id);

    // t3 is Standard lane -> clean-room review before t4 unlocks.
    let rev3 = wait_for_spawn_matching(&core, &backend, "t3-review", |c| {
        env_val(c, "SWARMOO_TASK_ID").is_some_and(|t| t.ends_with(":t3:review"))
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "t3",
        AuditLayer::SpecConformance,
        &find_worker_token(&rev3),
        "atomic rename compaction verified",
        None,
    )
    .await;
    backend.release(&rev3.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[&["-m", "unittest", "discover", "-s", "tests", "-v"]],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 5. Teamwork #1 — JSONL Task Ledger (Plan Approval + Rotation + Handoff + L1-L3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn teamwork_p5_taskledger_rotation_handoff_audit() {
    const TEST_LEDGER: &str = r#"import os
import tempfile
import unittest

class TestStore(unittest.TestCase):
    def test_append_and_replay(self):
        from src.store import TaskLedger
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "ledger.jsonl")
            l = TaskLedger(p)
            l.add("t1", "write spec", tags=["docs"])
            l.set_status("t1", "done")
            l2 = TaskLedger(p)
            self.assertEqual(l2.replay()["t1"]["status"], "done")

class TestQueryCli(unittest.TestCase):
    def test_filter_and_cli(self):
        from src.query import filter_tasks
        from src.cli import run_summary
        tasks = {
            "t1": {"id": "t1", "title": "a", "status": "done", "tags": ["docs"]},
            "t2": {"id": "t2", "title": "b", "status": "open", "tags": ["code"]},
        }
        self.assertEqual([t["id"] for t in filter_tasks(tasks, status="open")], ["t2"])
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "ledger.jsonl")
            self.assertEqual(run_summary(p), {"total": 0, "open": 0, "done": 0})

if __name__ == "__main__":
    unittest.main()
"#;
    const LEDGER_STORE: &str = r#"import json
import os

class TaskLedger:
    def __init__(self, path: str):
        self.path = path

    def _write(self, event: dict):
        with open(self.path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(event, sort_keys=True) + "\n")

    def add(self, task_id: str, title: str, tags=None):
        self._write({"op": "add", "id": task_id, "title": title, "status": "open", "tags": list(tags or [])})

    def set_status(self, task_id: str, status: str):
        self._write({"op": "status", "id": task_id, "status": status})

    def replay(self):
        out = {}
        if not os.path.exists(self.path):
            return out
        with open(self.path, "r", encoding="utf-8") as fh:
            for line in fh:
                if not line.strip():
                    continue
                ev = json.loads(line)
                if ev["op"] == "add":
                    out[ev["id"]] = {"id": ev["id"], "title": ev["title"], "status": ev["status"], "tags": ev["tags"]}
                elif ev["op"] == "status" and ev["id"] in out:
                    out[ev["id"]]["status"] = ev["status"]
        return out
"#;
    const LEDGER_QUERY: &str = r#"def filter_tasks(tasks: dict, status=None, tag=None):
    out = []
    for rec in tasks.values():
        if status is not None and rec["status"] != status:
            continue
        if tag is not None and tag not in rec["tags"]:
            continue
        out.append(rec)
    return sorted(out, key=lambda r: r["id"])
"#;
    const LEDGER_CLI: &str = r#"from src.store import TaskLedger
from src.query import filter_tasks

def run_summary(path: str):
    tasks = TaskLedger(path).replay()
    return {
        "total": len(tasks),
        "open": len(filter_tasks(tasks, status="open")),
        "done": len(filter_tasks(tasks, status="done")),
    }
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_ledger.py", TEST_LEDGER)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        if is_distiller(call) {
            return SpawnBehavior::done("dist-skip");
        }
        if call.run_id.starts_with("plan-") {
            return SpawnBehavior::hold("planner-1");
        }
        if call.run_id.starts_with("aud-") {
            return SpawnBehavior::hold(format!("aud-{}", call.run_id));
        }
        match env_val(call, "SWARMOO_MILESTONE_ID").as_deref() {
            Some("ms-1") => {
                write_rel(&call.plan.cwd, "src/store.py", LEDGER_STORE);
                SpawnBehavior::done("ms1-impl")
            }
            Some("ms-2") => {
                write_rel(&call.plan.cwd, "src/query.py", LEDGER_QUERY);
                write_rel(&call.plan.cwd, "src/cli.py", LEDGER_CLI);
                SpawnBehavior::done("ms2-impl")
            }
            _ => SpawnBehavior::done("other"),
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p5-ledger", repo.path()).await;

    let started = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "Build persistent JSONL task ledger".into(),
            constraints: vec!["preserve append-only durability".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![
                py_unittest_ratchet("ledger-store", Some("tests.test_ledger.TestStore")),
                py_unittest_ratchet("ledger-all", None),
            ],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                require_plan_approval: true,
                write_allowlist: vec!["src/**".into()],
                max_generations: 5,
                distiller_timeout_secs: 1,
                max_audit_attempts: 2,
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = started.summary.id.clone();
    let ext_dir = started.external_artifacts_dir.clone().unwrap();
    assert_eq!(started.summary.status, OrchestrationRunStatus::Planning);

    // Planner submits 2 sequential milestones via worker token -> human approves.
    let planner = wait_for_spawn_matching(&core, &backend, "planner", |c| {
        c.run_id.starts_with("plan-")
    })
    .await;
    let prop = core
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-1".into(),
                            seq_order: 1,
                            title: "JSONL storage and replay".into(),
                            description: "Implement append-only store".into(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec![],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec!["ledger-store".into()],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-2".into(),
                            seq_order: 2,
                            title: "Query filters and CLI summary".into(),
                            description: "Implement query and CLI".into(),
                            deps: vec!["ms-1".into()],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec![],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec!["ledger-all".into()],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: Some("2-milestone JSONL ledger plan".into()),
                },
            },
            Some(&find_worker_token(&planner)),
        )
        .await;
    assert!(matches!(
        prop,
        IpcResponse::OrchestrationRun(ref d)
            if d.summary.status == OrchestrationRunStatus::AwaitingPlanApproval
    ));
    backend.release(&planner.run_id);

    let approved = core
        .handle_request(IpcRequest::OrchestrationApprovePlan {
            run_id: run_id.clone(),
            approved: true,
            note: Some("approved".into()),
        })
        .await;
    assert!(matches!(
        approved,
        IpcResponse::OrchestrationRun(ref d) if d.summary.status == OrchestrationRunStatus::Running
    ));

    // Milestone 1 L2 + L3 clean-room audit -> checkpoint -> automatic rotation to generation 2.
    let ms1_l2 = wait_for_spawn_matching(&core, &backend, "ms1-l2", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-1")
            && call_prompt(c).contains("SpecConformance")
    })
    .await;
    let ms1_l3 = wait_for_spawn_matching(&core, &backend, "ms1-l3", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-1")
            && call_prompt(c).contains("AdversarialAudit")
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-1",
        AuditLayer::SpecConformance,
        &find_worker_token(&ms1_l2),
        "store matches spec",
        None,
    )
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-1",
        AuditLayer::AdversarialAudit,
        &find_worker_token(&ms1_l3),
        "append-only durability looks safe",
        None,
    )
    .await;
    backend.release(&ms1_l2.run_id);
    backend.release(&ms1_l3.run_id);

    wait_for_milestone_status(&core, &run_id, "ms-1", MilestoneStatus::Completed).await;
    let int_wt = core.paths().worktree_dir(&pid, &format!("orch-{run_id}"));
    assert!(
        find_checkpoint_commit(&int_wt, &run_id, "ms-1", 10)
            .unwrap()
            .is_some()
    );
    assert!(ext_dir.join("generations/gen-0002/handoff.md").exists());
    assert!(ext_dir.join("generations/gen-0002/handoff.json").exists());
    assert!(!repo.path().join(".swarmoo").exists());

    // Fetch gen-2 handoff ID and verify gen-2 Worker receives SWARMOO_HANDOFF_ID + Priority-0 Hot Memory.
    let gen2_ho = match core
        .handle_request(IpcRequest::OrchestrationHandoffGet {
            run_id: run_id.clone(),
            generation: Some(2),
            handoff_id: None,
        })
        .await
    {
        IpcResponse::GenerationHandoff(Some(ho)) => ho,
        other => panic!("expected gen-2 GenerationHandoff, got {other:?}"),
    };
    let ms2_impl = wait_for_spawn_matching(&core, &backend, "ms2-impl", |c| {
        c.run_id.starts_with("msw-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
    })
    .await;
    assert_eq!(env_val(&ms2_impl, "SWARMOO_GENERATION").as_deref(), Some("2"));
    assert_eq!(
        env_val(&ms2_impl, "SWARMOO_HANDOFF_ID").as_deref(),
        Some(gen2_ho.id.as_str())
    );
    let hot = read_hot_context(&ms2_impl);
    assert!(hot.contains("Build persistent JSONL task ledger"));
    assert!(hot.contains("preserve append-only durability"));
    assert!(hot.contains("ms-1"));

    // Milestone 2 L2 + L3 clean-room audit -> run completes without burning generation 3.
    let ms2_l2 = wait_for_spawn_matching(&core, &backend, "ms2-l2", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
            && call_prompt(c).contains("SpecConformance")
    })
    .await;
    let ms2_l3 = wait_for_spawn_matching(&core, &backend, "ms2-l3", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
            && call_prompt(c).contains("AdversarialAudit")
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-2",
        AuditLayer::SpecConformance,
        &find_worker_token(&ms2_l2),
        "query and CLI conform",
        None,
    )
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-2",
        AuditLayer::AdversarialAudit,
        &find_worker_token(&ms2_l3),
        "no defects found",
        None,
    )
    .await;
    backend.release(&ms2_l2.run_id);
    backend.release(&ms2_l3.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert_eq!(done.summary.current_generation, 2);
    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[&["-m", "unittest", "discover", "-s", "tests", "-v"]],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 6. Teamwork #2 — Markdown TOC & Anchor Checker (Nested Swarm + Nested Boost)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn teamwork_p6_markdown_toc_nested_modes() {
    const TEST_MDTOC: &str = r##"import unittest

class TestParser(unittest.TestCase):
    def test_extract_headings(self):
        from src.parser import extract_headings
        doc = "# Title\n## Setup\ntext\n## Setup\n"
        self.assertEqual(extract_headings(doc), [(1, "Title"), (2, "Setup"), (2, "Setup")])

class TestToc(unittest.TestCase):
    def test_render_toc(self):
        from src.toc import slugify, render_toc
        self.assertEqual(slugify("Hello World!"), "hello-world")
        self.assertEqual(render_toc([(1, "A"), (2, "B")]), "- [A](#a)\n  - [B](#b)")

class TestChecker(unittest.TestCase):
    def test_valid_anchors(self):
        from src.checker import find_broken_links
        doc = "# Intro\nSee [here](#intro).\n"
        self.assertEqual(find_broken_links(doc), [])
        self.assertEqual(find_broken_links("# Intro\n[bad](#missing)\n"), ["missing"])

if __name__ == "__main__":
    unittest.main()
"##;
    const MD_PARSER: &str = r#"import re

def extract_headings(text: str):
    out = []
    for line in text.splitlines():
        m = re.match(r"^(#{1,6})\s+(.+?)\s*$", line)
        if m:
            out.append((len(m.group(1)), m.group(2)))
    return out
"#;
    const MD_TOC: &str = r#"import re

def slugify(title: str) -> str:
    s = re.sub(r"[^a-z0-9\s-]", "", title.strip().lower())
    return re.sub(r"\s+", "-", s).strip("-")

def render_toc(headings) -> str:
    return "\n".join(
        f"{'  ' * (lvl - 1)}- [{title}](#{slugify(title)})"
        for lvl, title in headings
    )
"#;
    // Round 1 passes baseline tests, but misses duplicate heading disambiguation (#setup-1).
    const MD_CHECKER_R1: &str = r#"import re
from src.parser import extract_headings
from src.toc import slugify

def build_anchors(text: str):
    return {slugify(title) for _, title in extract_headings(text)}

def find_broken_links(text: str):
    anchors = build_anchors(text)
    return [m.group(1) for m in re.finditer(r"\]\(#([^)]+)\)", text) if m.group(1) not in anchors]
"#;
    const MD_CHECKER_R2: &str = r#"import re
from src.parser import extract_headings
from src.toc import slugify

def build_anchors(text: str):
    counts = {}
    anchors = set()
    for _, title in extract_headings(text):
        base = slugify(title)
        n = counts.get(base, 0)
        anchors.add(base if n == 0 else f"{base}-{n}")
        counts[base] = n + 1
    return anchors

def find_broken_links(text: str):
    anchors = build_anchors(text)
    return [m.group(1) for m in re.finditer(r"\]\(#([^)]+)\)", text) if m.group(1) not in anchors]
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_mdtoc.py", TEST_MDTOC)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        if is_distiller(call) {
            return SpawnBehavior::done("dist-skip");
        }
        let p = call_prompt(call);
        let tid = env_val(call, "SWARMOO_TASK_ID").unwrap_or_default();
        if call.run_id.starts_with("aud-") {
            SpawnBehavior::hold(format!("aud-{}", call.run_id))
        } else if p.contains("Challenge Boost run") {
            let sid = if p.contains("round 1") { "nboost-c1" } else { "nboost-c2" };
            SpawnBehavior::hold(sid)
        } else if tid.ends_with(":parse") {
            write_rel(&call.plan.cwd, "src/parser.py", MD_PARSER);
            SpawnBehavior::done("ms1-parse")
        } else if tid.ends_with(":toc") {
            write_rel(&call.plan.cwd, "src/toc.py", MD_TOC);
            SpawnBehavior::done("ms1-toc")
        } else if p.contains("round 2 improvement") {
            write_rel(&call.plan.cwd, "src/checker.py", MD_CHECKER_R2);
            SpawnBehavior::done("ms2-boost-author")
        } else if p.contains("Boost objective (round 1):") {
            write_rel(&call.plan.cwd, "src/checker.py", MD_CHECKER_R1);
            SpawnBehavior::done("ms2-boost-author")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p6-mdtoc", repo.path()).await;

    let started = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "Build Markdown TOC and anchor checker".into(),
            constraints: vec!["stdlib only".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![
                MilestoneSpec {
                    id: "ms-1".into(),
                    seq_order: 1,
                    title: "Parser and TOC via nested Swarm".into(),
                    description: "Parallel parser and TOC subtasks".into(),
                    deps: vec![],
                    execution_mode: MilestoneExecutionMode::Swarm,
                    scope: None,
                    write_allowlist: vec!["src/**".into()],
                    protected_paths: vec![],
                    allow_test_modification: false,
                    required_audit_layers: None,
                    criteria: vec![],
                    ratchet_ids: vec![],
                    inline_ratchets: vec![
                        py_unittest_ratchet("md-parse", Some("tests.test_mdtoc.TestParser")),
                        py_unittest_ratchet("md-toc", Some("tests.test_mdtoc.TestToc")),
                    ],
                    swarm_tasks: vec![
                        SwarmTaskSpec {
                            local_task_id: "parse".into(),
                            title: "Heading parser".into(),
                            description: String::new(),
                            deps: vec![],
                            scope: None,
                            write_allowlist: vec!["src/parser.py".into()],
                            lane: RiskLane::Fast,
                            ratchets: vec![py_unittest_ratchet(
                                "sub-parse",
                                Some("tests.test_mdtoc.TestParser"),
                            )],
                            criteria: vec![],
                        },
                        SwarmTaskSpec {
                            local_task_id: "toc".into(),
                            title: "TOC renderer".into(),
                            description: String::new(),
                            deps: vec![],
                            scope: None,
                            write_allowlist: vec!["src/toc.py".into()],
                            lane: RiskLane::Fast,
                            ratchets: vec![py_unittest_ratchet(
                                "sub-toc",
                                Some("tests.test_mdtoc.TestToc"),
                            )],
                            criteria: vec![],
                        },
                    ],
                },
                MilestoneSpec {
                    id: "ms-2".into(),
                    seq_order: 2,
                    title: "Anchor checker via nested Boost".into(),
                    description: "Challenge duplicate heading anchor handling".into(),
                    deps: vec!["ms-1".into()],
                    execution_mode: MilestoneExecutionMode::Boost,
                    scope: None,
                    write_allowlist: vec!["src/**".into()],
                    protected_paths: vec![],
                    allow_test_modification: false,
                    required_audit_layers: None,
                    criteria: vec![],
                    ratchet_ids: vec![],
                    inline_ratchets: vec![py_unittest_ratchet("md-all", None)],
                    swarm_tasks: vec![],
                },
            ],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_parallel_workers: 2,
                max_rounds: 3,
                max_generations: 5,
                distiller_timeout_secs: 1,
                write_allowlist: vec!["src/**".into()],
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = started.summary.id.clone();
    let ext_dir = started.external_artifacts_dir.clone().unwrap();

    // ms-1 nested Swarm completes -> parent L2 + L3 approve -> rotates to gen 2.
    let ms1_l2 = wait_for_spawn_matching(&core, &backend, "ms1-l2", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-1")
            && call_prompt(c).contains("SpecConformance")
    })
    .await;
    let ms1_l3 = wait_for_spawn_matching(&core, &backend, "ms1-l3", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-1")
            && call_prompt(c).contains("AdversarialAudit")
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-1",
        AuditLayer::SpecConformance,
        &find_worker_token(&ms1_l2),
        "parser and toc merged cleanly",
        None,
    )
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-1",
        AuditLayer::AdversarialAudit,
        &find_worker_token(&ms1_l3),
        "no nested swarm defects",
        None,
    )
    .await;
    backend.release(&ms1_l2.run_id);
    backend.release(&ms1_l3.run_id);
    wait_for_milestone_status(&core, &run_id, "ms-1", MilestoneStatus::Completed).await;
    assert!(ext_dir.join("generations/gen-0002/handoff.md").exists());

    // ms-2 nested Boost: round 1 BLOCKER on duplicate anchors -> round 2 fix -> approve.
    let bc1 = wait_for_spawn_matching(&core, &backend, "ms2-boost-chal-1", |c| {
        call_prompt(c).contains("Challenge Boost run") && call_prompt(c).contains("round 1")
    })
    .await;
    submit_audit_blocker(
        &core,
        &run_id,
        "ms-2:boost",
        AuditLayer::Challenge,
        &find_worker_token(&bc1),
        "src/checker.py",
        "duplicate heading anchors missing numeric suffix",
        "second '## Setup' heading must generate #setup-1",
    )
    .await;
    backend.release(&bc1.run_id);

    let bc2 = wait_for_spawn_matching(&core, &backend, "ms2-boost-chal-2", |c| {
        call_prompt(c).contains("Challenge Boost run") && call_prompt(c).contains("round 2")
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-2:boost",
        AuditLayer::Challenge,
        &find_worker_token(&bc2),
        "duplicate anchors disambiguated",
        None,
    )
    .await;
    backend.release(&bc2.run_id);

    // Parent L2 + L3 clean-room audit for ms-2.
    let ms2_l2 = wait_for_spawn_matching(&core, &backend, "ms2-l2", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
            && call_prompt(c).contains("SpecConformance")
    })
    .await;
    let ms2_l3 = wait_for_spawn_matching(&core, &backend, "ms2-l3", |c| {
        c.run_id.starts_with("aud-")
            && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
            && call_prompt(c).contains("AdversarialAudit")
    })
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-2",
        AuditLayer::SpecConformance,
        &find_worker_token(&ms2_l2),
        "checker matches spec",
        None,
    )
    .await;
    submit_audit_ok(
        &core,
        &run_id,
        "ms-2",
        AuditLayer::AdversarialAudit,
        &find_worker_token(&ms2_l3),
        "duplicate anchor handling verified",
        None,
    )
    .await;
    backend.release(&ms2_l2.run_id);
    backend.release(&ms2_l3.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    assert_eq!(done.summary.current_generation, 2);
    let gen2 = match core
        .handle_request(IpcRequest::OrchestrationHandoffGet {
            run_id: run_id.clone(),
            generation: Some(2),
            handoff_id: None,
        })
        .await
    {
        IpcResponse::GenerationHandoff(Some(ho)) => ho,
        other => panic!("expected gen-2 handoff, got {other:?}"),
    };
    assert!(gen2.truth.completed_milestone_ids.contains("ms-1"));

    // Verify nested Boost verdicts live strictly under "ms-2:boost" without colliding with parent "ms-2".
    let parent_ms2_verdicts = core
        .store()
        .list_audit_verdicts(&run_id, Some("ms-2"), false)
        .unwrap();
    assert!(
        parent_ms2_verdicts
            .iter()
            .all(|v| v.layer != AuditLayer::Challenge && !v.id.contains(":boost")),
        "parent ms-2 verdicts must never contain nested Boost verdicts: {parent_ms2_verdicts:?}"
    );
    let boost_ms2_verdicts = core
        .store()
        .list_audit_verdicts(&run_id, Some("ms-2:boost"), false)
        .unwrap();
    assert!(
        boost_ms2_verdicts.iter().any(|v| v.layer == AuditLayer::Challenge)
            && boost_ms2_verdicts
                .iter()
                .any(|v| v.layer == AuditLayer::DeterministicRatchet),
        "nested Boost verdicts must be keyed under ms-2:boost: {boost_ms2_verdicts:?}"
    );

    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[
            &["-m", "unittest", "discover", "-s", "tests", "-v"],
            &[
                "-c",
                "from src.checker import find_broken_links; assert find_broken_links('# Setup\\n# Setup\\n[ok](#setup-1)\\n') == []",
            ],
        ],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 7. Goal #1 — Cron Next-N-Runs Calculator (Single Milestone, L1+L2 Default)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_p7_croncalc_single_milestone() {
    const TEST_CRON: &str = r#"import datetime
import unittest
from src.croncalc import next_runs

class TestCron(unittest.TestCase):
    def test_step_and_range(self):
        start = datetime.datetime(2026, 1, 1, 0, 0)
        got = next_runs("*/15 9-10 * * *", start, 3)
        self.assertEqual(got, [
            datetime.datetime(2026, 1, 1, 9, 0),
            datetime.datetime(2026, 1, 1, 9, 15),
            datetime.datetime(2026, 1, 1, 9, 30),
        ])

    def test_invalid_expr(self):
        with self.assertRaises(ValueError):
            next_runs("* * *", datetime.datetime(2026, 1, 1, 0, 0), 1)

if __name__ == "__main__":
    unittest.main()
"#;
    const CRON_IMPL: &str = r#"import datetime

def _expand_field(expr: str, lo: int, hi: int) -> set:
    values = set()
    for part in expr.split(","):
        step = 1
        if "/" in part:
            base, step_s = part.split("/", 1)
            step = int(step_s)
        else:
            base = part
        if base == "*":
            a, b = lo, hi
        elif "-" in base:
            a_s, b_s = base.split("-", 1)
            a, b = int(a_s), int(b_s)
        else:
            a = b = int(base)
        if a < lo or b > hi or a > b or step <= 0:
            raise ValueError(f"invalid cron field: {expr}")
        values.update(range(a, b + 1, step))
    return values

def next_runs(expr: str, start: datetime.datetime, count: int):
    fields = expr.split()
    if len(fields) != 5:
        raise ValueError("cron expression must have 5 fields")
    mins = _expand_field(fields[0], 0, 59)
    hours = _expand_field(fields[1], 0, 23)
    days = _expand_field(fields[2], 1, 31)
    months = _expand_field(fields[3], 1, 12)
    dows = _expand_field(fields[4], 0, 6)
    cur = start.replace(second=0, microsecond=0) + datetime.timedelta(minutes=1)
    out = []
    limit = cur + datetime.timedelta(days=366)
    while len(out) < count and cur <= limit:
        py_cron_dow = (cur.weekday() + 1) % 7
        if (
            cur.month in months
            and cur.day in days
            and py_cron_dow in dows
            and cur.hour in hours
            and cur.minute in mins
        ):
            out.append(cur)
        cur += datetime.timedelta(minutes=1)
    return out
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_croncalc.py", TEST_CRON)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        if call.run_id.starts_with("aud-") {
            SpawnBehavior::hold(format!("aud-{}", call.run_id))
        } else if call.run_id.starts_with("msw-") {
            write_rel(&call.plan.cwd, "src/croncalc.py", CRON_IMPL);
            SpawnBehavior::done("cron-impl")
        } else {
            SpawnBehavior::done("other")
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p7-cron", repo.path()).await;

    let started = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "Implement 5-field cron next-N-runs calculator".into(),
            constraints: vec!["stdlib datetime only".into()],
            spec_key: None,
            criteria: vec![
                CompletionCriterion::RatchetPass {
                    ratchet_id: "croncalc-unittest".into(),
                },
                CompletionCriterion::FileExists {
                    path: "src/croncalc.py".into(),
                },
                CompletionCriterion::FileMatchesRegex {
                    path: "src/croncalc.py".into(),
                    pattern: "def next_runs".into(),
                    must_match: true,
                },
            ],
            inline_ratchets: vec![py_unittest_ratchet("croncalc-unittest", None)],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                auto_decompose: false,
                write_allowlist: vec!["src/**".into()],
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = started.summary.id.clone();

    assert_eq!(started.summary.strategy, OrchestrationStrategy::Teamwork);
    assert_eq!(started.summary.entry_alias.as_deref(), Some("goal"));
    assert_eq!(started.milestones.len(), 1);
    assert_eq!(started.milestones[0].id, "ms-goal-1");
    assert_eq!(
        started.milestones[0].required_audit_layers,
        vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance]
    );

    let l2 = wait_for_spawn_matching(&core, &backend, "goal-l2", |c| {
        c.run_id.starts_with("aud-") && call_prompt(c).contains("SpecConformance")
    })
    .await;
    assert!(
        !backend
            .calls()
            .iter()
            .any(|c| call_prompt(c).contains("AdversarialAudit")),
        "Goal with RatchetPass must default to L1+L2 without spawning L3"
    );
    submit_audit_ok(
        &core,
        &run_id,
        "ms-goal-1",
        AuditLayer::SpecConformance,
        &find_worker_token(&l2),
        "cron calculator satisfies all objective criteria",
        None,
    )
    .await;
    backend.release(&l2.run_id);

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    let int_wt = core.paths().worktree_dir(&pid, &format!("orch-{run_id}"));
    assert!(
        find_checkpoint_commit(&int_wt, &run_id, "ms-goal-1", 10)
            .unwrap()
            .is_some()
    );
    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[&["-m", "unittest", "discover", "-s", "tests", "-v"]],
    );
    core.shutdown().await;
}

// ---------------------------------------------------------------------------
// 8. Goal #2 — .env Validator & Secret-Safe Diff CLI (auto_decompose=true)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn goal_p8_envdiff_auto_decompose() {
    const TEST_ENVDIFF: &str = r##"import unittest

class TestParser(unittest.TestCase):
    def test_parse_env(self):
        from src.parser import parse_env
        got = parse_env("# comment\nAPP_ENV=dev\nAPI_TOKEN=secret123\n")
        self.assertEqual(got, {"APP_ENV": "dev", "API_TOKEN": "secret123"})

class TestDiff(unittest.TestCase):
    def test_secret_safe_diff(self):
        from src.diff import diff_env
        out = diff_env("APP_ENV=dev\nAPI_TOKEN=oldsecret\n", "APP_ENV=prod\nAPI_TOKEN=newsecret\nNEW_KEY=ok\n")
        self.assertIn("APP_ENV: dev -> prod", out)
        self.assertIn("API_TOKEN: [REDACTED] -> [REDACTED]", out)
        self.assertNotIn("oldsecret", out)
        self.assertNotIn("newsecret", out)
        self.assertIn("+ NEW_KEY", out)

if __name__ == "__main__":
    unittest.main()
"##;
    const ENV_PARSER: &str = r##"def parse_env(text: str) -> dict:
    out = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" not in line:
            raise ValueError(f"invalid env line: {raw}")
        k, v = line.split("=", 1)
        key = k.strip()
        if not key:
            raise ValueError(f"empty key in line: {raw}")
        out[key] = v.strip()
    return out
"##;
    const ENV_DIFF: &str = r#"from src.parser import parse_env

_SECRET_HINTS = ("TOKEN", "SECRET", "KEY", "PASSWORD")

def _safe(k: str, v: str) -> str:
    return "[REDACTED]" if any(h in k.upper() for h in _SECRET_HINTS) else v

def diff_env(left_text: str, right_text: str) -> str:
    left, right = parse_env(left_text), parse_env(right_text)
    lines = []
    for k in sorted(set(left) | set(right)):
        if k not in left:
            lines.append(f"+ {k}")
        elif k not in right:
            lines.append(f"- {k}")
        elif left[k] != right[k]:
            lines.append(f"{k}: {_safe(k, left[k])} -> {_safe(k, right[k])}")
    return "\n".join(lines)
"#;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_py_repo(repo.path(), &[("tests/test_envdiff.py", TEST_ENVDIFF)]);

    let backend = ScriptedRepoWorkerBackend::new(|call, _| {
        if is_distiller(call) {
            return SpawnBehavior::done("dist-skip");
        }
        if call.run_id.starts_with("plan-") {
            return SpawnBehavior::hold("planner-envdiff");
        }
        if call.run_id.starts_with("aud-") {
            return SpawnBehavior::hold(format!("aud-{}", call.run_id));
        }
        match env_val(call, "SWARMOO_MILESTONE_ID").as_deref() {
            Some("ms-1") => {
                write_rel(&call.plan.cwd, "src/parser.py", ENV_PARSER);
                SpawnBehavior::done("env-ms1")
            }
            Some("ms-2") => {
                write_rel(&call.plan.cwd, "src/diff.py", ENV_DIFF);
                SpawnBehavior::done("env-ms2")
            }
            _ => SpawnBehavior::done("other"),
        }
    });

    let core = start_real_ratchet_core(
        home.path(),
        [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy],
        backend.clone(),
    )
    .await;
    let pid = setup_project(&core, "p8-envdiff", repo.path()).await;

    let caller_criteria = vec![
        CompletionCriterion::FileExists {
            path: "src/parser.py".into(),
        },
        CompletionCriterion::FileExists {
            path: "src/diff.py".into(),
        },
        CompletionCriterion::FileMatchesRegex {
            path: "src/diff.py".into(),
            pattern: r"\[REDACTED\]".into(),
            must_match: true,
        },
    ];
    let started = start_orch(
        &core,
        OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Goal,
            objective: "Build .env validator and secret-safe diff CLI".into(),
            constraints: vec!["never print secret values".into()],
            spec_key: None,
            criteria: caller_criteria.clone(),
            // Runs safely across both ms-1 and ms-2; full TestParser+TestDiff verified on landed branch.
            inline_ratchets: vec![py_unittest_ratchet(
                "envdiff-parser",
                Some("tests.test_envdiff.TestParser"),
            )],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                auto_decompose: true,
                require_plan_approval: false,
                write_allowlist: vec!["src/**".into()],
                max_generations: 5,
                distiller_timeout_secs: 1,
                ..Default::default()
            },
        },
    )
    .await;
    let run_id = started.summary.id.clone();
    let ext_dir = started.external_artifacts_dir.clone().unwrap();
    assert_eq!(started.summary.strategy, OrchestrationStrategy::Teamwork);
    assert_eq!(started.summary.entry_alias.as_deref(), Some("goal"));
    assert_eq!(started.summary.status, OrchestrationRunStatus::Planning);

    // Planner proposes 2 milestones omitting caller criteria -> daemon retains them on ms-2.
    let planner = wait_for_spawn_matching(&core, &backend, "planner", |c| {
        c.run_id.starts_with("plan-")
    })
    .await;
    let planned = match core
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-1".into(),
                            seq_order: 1,
                            title: ".env parser".into(),
                            description: "Parse and validate .env files".into(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec![],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-2".into(),
                            seq_order: 2,
                            title: "Secret-safe diff".into(),
                            description: "Diff two .env files with secret redaction".into(),
                            deps: vec!["ms-1".into()],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec![],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: Some("decomposed envdiff goal".into()),
                },
            },
            Some(&find_worker_token(&planner)),
        )
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    backend.release(&planner.run_id);

    assert_eq!(planned.summary.status, OrchestrationRunStatus::Running);
    for c in &caller_criteria {
        assert!(
            planned.milestones[1].criteria.contains(c),
            "original Goal criterion {c:?} must be retained on final decomposed milestone"
        );
    }
    // Caller criteria contain no RatchetPass -> L1+L2+L3 default enforced on both milestones.
    for ms in &planned.milestones {
        assert_eq!(
            ms.required_audit_layers,
            vec![
                AuditLayer::DeterministicRatchet,
                AuditLayer::SpecConformance,
                AuditLayer::AdversarialAudit,
            ]
        );
    }

    // Complete ms-1 clean-room L2 + L3 -> handoff rotation to gen 2.
    for (ms_id, expect_gen2) in [("ms-1", false), ("ms-2", true)] {
        if expect_gen2 {
            let ms2_impl = wait_for_spawn_matching(&core, &backend, "ms2-impl", |c| {
                c.run_id.starts_with("msw-")
                    && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some("ms-2")
            })
            .await;
            assert_eq!(env_val(&ms2_impl, "SWARMOO_GENERATION").as_deref(), Some("2"));
            assert!(env_val(&ms2_impl, "SWARMOO_HANDOFF_ID").is_some());
            assert!(ext_dir.join("generations/gen-0002/handoff.md").exists());
        }
        let l2 = wait_for_spawn_matching(&core, &backend, &format!("{ms_id}-l2"), |c| {
            c.run_id.starts_with("aud-")
                && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some(ms_id)
                && call_prompt(c).contains("SpecConformance")
        })
        .await;
        let l3 = wait_for_spawn_matching(&core, &backend, &format!("{ms_id}-l3"), |c| {
            c.run_id.starts_with("aud-")
                && env_val(c, "SWARMOO_MILESTONE_ID").as_deref() == Some(ms_id)
                && call_prompt(c).contains("AdversarialAudit")
        })
        .await;
        submit_audit_ok(
            &core,
            &run_id,
            ms_id,
            AuditLayer::SpecConformance,
            &find_worker_token(&l2),
            "milestone matches goal spec",
            None,
        )
        .await;
        submit_audit_ok(
            &core,
            &run_id,
            ms_id,
            AuditLayer::AdversarialAudit,
            &find_worker_token(&l3),
            "secret redaction intact",
            None,
        )
        .await;
        backend.release(&l2.run_id);
        backend.release(&l3.run_id);
        wait_for_milestone_status(&core, &run_id, ms_id, MilestoneStatus::Completed).await;
    }

    let done = wait_for_status(&core, &run_id, OrchestrationRunStatus::Completed).await;
    verify_python_on_branch(
        repo.path(),
        done.summary.branch.as_deref().unwrap(),
        &[&["-m", "unittest", "discover", "-s", "tests", "-v"]],
    );
    core.shutdown().await;
}
