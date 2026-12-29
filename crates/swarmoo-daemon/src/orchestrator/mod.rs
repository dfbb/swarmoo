use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use swarmoo_cli_adapter::{WorkerLaunchSpec, WorkerStreamEvent, build_worker_launch_plan};
use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, BlackboardTask, BotRole, EngineKind,
    InboxCategory, IpcEvent, OrchestrationConfig, OrchestrationRunDetail, OrchestrationRunStatus,
    OrchestrationRunSummary, OrchestrationStartSpec, OrchestrationStrategy,
    OrchestrationStrategyInput, Project, RatchetSpec, ResolvedCapabilityBundle, ReviewFinding,
    TaskExecutionMode, TaskStatus, WorkerRunRecord, WorkerRunRole, WorkerRunStatus,
    redact_secrets,
};
use swarmoo_memory::compile_hot_memory_from_store;
use swarmoo_worktree::{DEFAULT_SHIM_TOOLS, compute_diff_digest, generate_shims, run_git};
use tokio::sync::{Mutex as AsyncMutex, watch};
use uuid::Uuid;

use crate::core::{DaemonCore, augmented_user_path, err_store};
use crate::lease::normalize_rel_path;
use crate::orchestrator::auth::{CallerPrincipal, WorkerTokenBinding};
use crate::ratchet::FileSnapshot;
use crate::scheduler::{
    self, is_git_worktree_project, post_user_inbox, resolve_or_load_bundle,
};
use crate::worker_runner::{WorkerStreamOutcome, consume_worker_stream};

pub mod anti_tamper;
pub mod audit;
pub mod auth;
pub mod boost;
pub mod bus;
pub mod criteria;
pub mod handoff_ops;
pub mod swarm;
pub mod teamwork;

use parking_lot::Mutex;
use swarmoo_core::{InboxItem, InboxStatus, ProposedRatchetStatus};

/// RAM-only coordinator runtime state for active orchestration runs.
#[derive(Default)]
pub struct OrchestrationState {
    pub(crate) dispatch_lock: AsyncMutex<()>,
    pub(crate) last_dispatched_project_id: Mutex<Option<String>>,
    pub(crate) active_worker_activity: Mutex<HashMap<String, i64>>,
    pub(crate) reap_watchers: Mutex<HashMap<String, watch::Receiver<bool>>>,
    pub(crate) pre_snapshots: Mutex<HashMap<String, FileSnapshot>>,
    pub(crate) pending_mention_followups: Mutex<HashMap<String, Vec<String>>>,
    pub(crate) boost_runtime: Mutex<HashMap<String, boost::BoostRuntimeState>>,
    pub(crate) swarm_task_bases: Mutex<HashMap<String, String>>,
    pub(crate) swarm_task_worktrees: Mutex<HashMap<String, (PathBuf, String)>>,
    pub(crate) swarm_task_repair_counts: Mutex<HashMap<String, u32>>,
    pub(crate) swarm_task_last_session: Mutex<HashMap<String, (EngineKind, String)>>,
    pub(crate) swarm_task_pending_prompt: Mutex<HashMap<String, String>>,
    pub(crate) teamwork_runtime: Mutex<HashMap<String, teamwork::TeamworkRuntimeState>>,
    pub(crate) audit_respawn_counts: Mutex<HashMap<String, u32>>,
    pub(crate) auditing_in_flight: Mutex<HashSet<String>>,
}

impl OrchestrationState {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn touch_worker_activity(&self, worker_run_id: &str, now: i64) {
        self.active_worker_activity
            .lock()
            .insert(worker_run_id.to_string(), now);
    }

    pub(crate) fn last_activity(&self, worker_run_id: &str) -> Option<i64> {
        self.active_worker_activity
            .lock()
            .get(worker_run_id)
            .copied()
    }

    pub(crate) fn register_reap_signal(&self, worker_run_id: &str) -> watch::Sender<bool> {
        let (tx, rx) = watch::channel(false);
        self.reap_watchers
            .lock()
            .insert(worker_run_id.to_string(), rx);
        tx
    }

    /// Awaits worker reap confirmation; returns `true` only once the worker task finishes
    /// cleanup (or no active watcher exists), and `false` if the wait timed out.
    pub(crate) async fn wait_for_reap(&self, worker_run_id: &str) -> bool {
        let maybe_rx = self.reap_watchers.lock().get(worker_run_id).cloned();
        match maybe_rx {
            Some(mut rx) => tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&done| done))
                .await
                .is_ok(),
            None => true,
        }
    }
}

/// Cancels an active worker and waits for confirmed process-group reap (re-issuing cancel once
/// on timeout) so callers never release ScopeLeases or spawn replacements over a live writer.
pub(crate) async fn cancel_and_confirm_reap(core: &DaemonCore, worker_run_id: &str) -> bool {
    core.scheduler.request_cancel(worker_run_id);
    if core.orchestration.wait_for_reap(worker_run_id).await {
        return true;
    }
    core.scheduler.request_cancel(worker_run_id);
    core.orchestration.wait_for_reap(worker_run_id).await
}

/// Counts live `Running` workers across legacy Scheduler and all Orchestration strategies.
pub(crate) fn global_active_worker_count(core: &DaemonCore) -> usize {
    let db_running = core
        .store
        .list_worker_runs_filtered(None, None, None, Some(WorkerRunStatus::Running), None)
        .map(|v| v.len())
        .unwrap_or(0);
    db_running.max(core.scheduler.active_run_count())
}

/// Returns `true` when the global `max_concurrent_workers` pool still has free capacity.
pub(crate) fn has_global_worker_slot(core: &DaemonCore) -> bool {
    let cap = core.config.lock().scheduler.max_concurrent_workers.max(1);
    global_active_worker_count(core) < cap
}

/// Ensures `reap_watchers` removal and `reap_tx.send(true)` fire only AFTER post-exit DB
/// updates and `on_done` complete (and still fire on panic unwind so waiters never stall).
pub(crate) struct ReapGuard {
    core: Arc<DaemonCore>,
    worker_run_id: String,
    tx: Option<watch::Sender<bool>>,
}

impl ReapGuard {
    pub(crate) fn new(
        core: Arc<DaemonCore>,
        worker_run_id: String,
        tx: watch::Sender<bool>,
    ) -> Self {
        Self {
            core,
            worker_run_id,
            tx: Some(tx),
        }
    }
}

impl Drop for ReapGuard {
    fn drop(&mut self) {
        self.core
            .orchestration
            .reap_watchers
            .lock()
            .remove(&self.worker_run_id);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(true);
        }
    }
}

pub(crate) fn make_run_id(strategy: OrchestrationStrategy) -> String {
    let short = &Uuid::new_v4().simple().to_string()[..12];
    format!("{}-{short}", strategy.as_str())
}

pub(crate) fn artifacts_dir_for(core: &DaemonCore, project_id: &str, run_id: &str) -> PathBuf {
    core.paths().orchestration_dir(project_id, run_id)
}

pub(crate) fn validate_orch_write_allowlist(
    patterns: &[String],
) -> Result<Vec<String>, (String, String)> {
    let mut normalized = Vec::with_capacity(patterns.len());
    for raw in patterns {
        let trimmed = raw.trim().replace('\\', "/");
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            return Err((
                "invalid_write_allowlist".into(),
                format!("write_allowlist entry must be relative: {raw}"),
            ));
        }
        if Path::new(&trimmed)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err((
                "invalid_write_allowlist".into(),
                format!("write_allowlist entry must not contain '..': {raw}"),
            ));
        }
        let cleaned = normalize_rel_path(&trimmed);
        if cleaned == ".swarmoo" || cleaned.starts_with(".swarmoo/") {
            return Err((
                "invalid_write_allowlist".into(),
                format!("write_allowlist cannot target protected .swarmoo/**: {raw}"),
            ));
        }
        if !cleaned.is_empty() {
            normalized.push(cleaned);
        }
    }
    Ok(normalized)
}

/// Validates a DAG of `(node_id, deps)` pairs using 3-color DFS.
pub fn validate_dag_nodes(nodes: &[(String, Vec<String>)]) -> Result<(), (String, String)> {
    let ids: HashSet<&str> = nodes.iter().map(|(id, _)| id.as_str()).collect();
    let mut adj: BTreeMap<&str, &[String]> = BTreeMap::new();
    for (id, deps) in nodes {
        for dep in deps {
            if dep == id {
                return Err((
                    "invalid_dag_cycle".into(),
                    format!("cycle detected: {id} -> {id}"),
                ));
            }
            if !ids.contains(dep.as_str()) {
                return Err((
                    "unknown_dependency".into(),
                    format!("unknown dependency '{dep}' referenced by '{id}'"),
                ));
            }
        }
        adj.insert(id.as_str(), deps.as_slice());
    }

    // 0 = unvisited, 1 = visiting, 2 = done
    let mut color: HashMap<&str, u8> = HashMap::new();
    let mut stack: Vec<&str> = Vec::new();

    fn dfs<'a>(
        node: &'a str,
        adj: &BTreeMap<&'a str, &'a [String]>,
        color: &mut HashMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> Option<String> {
        color.insert(node, 1);
        stack.push(node);
        if let Some(deps) = adj.get(node) {
            for dep in *deps {
                let d = dep.as_str();
                match color.get(d).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|&n| n == d).unwrap_or(0);
                        let mut cycle: Vec<&str> = stack[start..].to_vec();
                        cycle.push(d);
                        return Some(cycle.join(" -> "));
                    }
                    0 => {
                        if let Some(found) = dfs(d, adj, color, stack) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        color.insert(node, 2);
        None
    }

    for &node in adj.keys() {
        if color.get(node).copied().unwrap_or(0) == 0
            && let Some(cycle) = dfs(node, &adj, &mut color, &mut stack)
        {
            return Err((
                "invalid_dag_cycle".into(),
                format!("cycle detected: {cycle}"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn compute_unit_diff_digest(
    worktree_path: &Path,
    base_commit_sha: Option<&str>,
    pre_snapshot: Option<&FileSnapshot>,
) -> String {
    if let Some(base) = base_commit_sha
        && let Ok(digest) = compute_diff_digest(worktree_path, base)
    {
        return digest;
    }
    let snap = FileSnapshot::capture(worktree_path);
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    if let Ok(after) = snap {
        for (path, fp) in &after.files {
            if let Some(before) = pre_snapshot
                && before.files.get(path) == Some(fp)
            {
                continue;
            }
            sha2::Digest::update(&mut hasher, path.as_bytes());
            sha2::Digest::update(&mut hasher, b"\0");
            sha2::Digest::update(&mut hasher, fp.sha256.as_bytes());
            sha2::Digest::update(&mut hasher, b"\n");
        }
        if let Some(before) = pre_snapshot {
            for path in before.files.keys() {
                if !after.files.contains_key(path) {
                    sha2::Digest::update(&mut hasher, b"DEL\0");
                    sha2::Digest::update(&mut hasher, path.as_bytes());
                    sha2::Digest::update(&mut hasher, b"\n");
                }
            }
        }
    }
    let out = sha2::Digest::finalize(hasher);
    out.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn build_audit_snapshot_ref(
    worktree_path: &Path,
    base_commit_sha: Option<&str>,
    pre_snapshot: Option<&FileSnapshot>,
    audit_config_version: u32,
) -> AuditSnapshotRef {
    AuditSnapshotRef {
        audited_diff_digest: compute_unit_diff_digest(worktree_path, base_commit_sha, pre_snapshot),
        audited_base_commit_sha: base_commit_sha.map(str::to_string),
        audit_config_version,
    }
}

pub(crate) fn make_synthetic_task(
    project_id: &str,
    task_id: &str,
    title: &str,
    description: &str,
    scope: &str,
    write_allowlist: Vec<String>,
    ratchets: Vec<RatchetSpec>,
    orch_run_id: &str,
    milestone_id: Option<String>,
) -> BlackboardTask {
    BlackboardTask {
        id: task_id.to_string(),
        project_id: project_id.to_string(),
        swarm_id: None,
        title: title.to_string(),
        description: description.to_string(),
        deps: vec![],
        lane: swarmoo_core::RiskLane::Full,
        execution_mode: TaskExecutionMode::Single,
        scope: scope.to_string(),
        write_allowlist,
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets,
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::InProgress,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: Some(orch_run_id.to_string()),
        milestone_id,
        local_task_id: None,
        criteria: vec![],
    }
}

pub async fn start_run(
    core: &Arc<DaemonCore>,
    spec: OrchestrationStartSpec,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let (strategy, entry_alias) = spec.strategy.normalize();
    match strategy {
        OrchestrationStrategy::Boost => boost::start_boost(core, spec, entry_alias).await,
        OrchestrationStrategy::Swarm => swarm::start_swarm(core, spec, entry_alias).await,
        OrchestrationStrategy::Teamwork => teamwork::start_teamwork(core, spec, entry_alias).await,
    }
}

pub fn list_runs(
    core: &DaemonCore,
    project_id: Option<&str>,
    strategy: Option<OrchestrationStrategyInput>,
    status: Option<OrchestrationRunStatus>,
    limit: Option<usize>,
) -> Result<Vec<OrchestrationRunSummary>, (String, String)> {
    let mut rows = core
        .store
        .list_orchestration_run_summaries(project_id, status, None)
        .map_err(err_store)?;
    if let Some(strat_in) = strategy {
        match strat_in {
            OrchestrationStrategyInput::Goal => {
                rows.retain(|r| r.entry_alias.as_deref() == Some("goal"));
            }
            other => {
                let (strat, _) = other.normalize();
                rows.retain(|r| r.strategy == strat);
            }
        }
    }
    if let Some(max) = limit {
        rows.truncate(max);
    }
    Ok(rows)
}

pub fn get_run(core: &DaemonCore, run_id: &str) -> Result<OrchestrationRunDetail, (String, String)> {
    let rec = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("orchestration run not found: {run_id}"),
            )
        })?;
    let ext = artifacts_dir_for(core, &rec.project_id, &rec.id);
    core.store
        .get_orchestration_run_detail(run_id, Some(ext))
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("orchestration run not found: {run_id}"),
            )
        })
}

pub async fn cancel_run(
    core: &Arc<DaemonCore>,
    run_id: &str,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let _dispatch_guard = core.orchestration.dispatch_lock.lock().await;
    let initial = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("orchestration run not found: {run_id}"),
            )
        })?;
    if initial.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("orchestration run '{run_id}' is already {:?}", initial.status),
        ));
    }

    // Cancel every active worker run belonging to this orchestration run and confirm reap
    // BEFORE releasing ScopeLeases so no live child process can write to an unleased tree.
    let active_workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), Some(WorkerRunStatus::Running), None)
        .unwrap_or_default();
    for w in &active_workers {
        core.scheduler.request_cancel(&w.id);
    }
    let mut unreaped = Vec::new();
    for w in &active_workers {
        if !cancel_and_confirm_reap(core, &w.id).await {
            unreaped.push(w.id.clone());
        }
    }
    if !unreaped.is_empty() {
        return Err((
            "worker_reap_timeout".into(),
            format!(
                "refusing to release leases before worker reap confirmed: {}",
                unreaped.join(", ")
            ),
        ));
    }

    // Cancel non-done tasks owned by this orchestration run and release their leases.
    if let Ok(tasks) = core.store.list_tasks_by_orchestration(run_id, None) {
        for mut task in tasks {
            if task.status != TaskStatus::Done {
                task.status = TaskStatus::Escalated;
                task.pow_status = Some("cancelled".into());
                task.active_run_ids.clear();
                let _ = core.store.upsert_task(task.clone()).await;
                core.emit_event(IpcEvent::TaskUpdated(task.clone()));
            }
            core.scheduler.leases.lock().release_for_task(&task.id);
            let _ = core.store.release_scope_lease(&task.id).await;
        }
    }
    if let Ok(milestones) = core.store.list_orchestration_milestones(run_id) {
        for ms in milestones {
            let ms_lease = format!("{run_id}:ms:{}", ms.id);
            core.scheduler.leases.lock().release_for_task(&ms_lease);
            let _ = core.store.release_scope_lease(&ms_lease).await;
            core.orchestration
                .pre_snapshots
                .lock()
                .remove(&format!("ms:{run_id}:{}", ms.id));
            core.orchestration
                .boost_runtime
                .lock()
                .remove(&format!("{run_id}:ms:{}", ms.id));
        }
    }
    let boost_lease_task = format!("{run_id}:boost");
    core.scheduler.leases.lock().release_for_task(&boost_lease_task);
    let _ = core.store.release_scope_lease(&boost_lease_task).await;

    // Re-read after workers finish reaping so post-exit token accounting is preserved.
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("orchestration run not found: {run_id}"),
            )
        })?;
    let now = core.now_utc_ts();
    run.status = OrchestrationRunStatus::Cancelled;
    run.finished_at = Some(now);
    run.updated_at = now;
    core.store
        .upsert_orchestration_run(run.clone())
        .await
        .map_err(err_store)?;
    core.orchestration.boost_runtime.lock().remove(run_id);
    core.orchestration.teamwork_runtime.lock().remove(run_id);

    let detail = get_run(core, run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    Ok(detail)
}

#[allow(clippy::too_many_arguments)]
pub async fn submit_audit(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    milestone_scope: &str,
    layer: AuditLayer,
    approved: bool,
    summary: String,
    findings: Vec<ReviewFinding>,
    winner_candidate: Option<String>,
) -> Result<AuditVerdict, (String, String)> {
    match layer {
        AuditLayer::Challenge => {
            boost::submit_challenge_verdict(
                core,
                principal,
                run_id,
                milestone_scope,
                approved,
                summary,
                findings,
                winner_candidate,
            )
            .await
        }
        AuditLayer::DeterministicRatchet => Err((
            "untrusted_audit_origin".into(),
            "Layer 1 DeterministicRatchet verdicts are strictly Daemon-internal".into(),
        )),
        AuditLayer::SpecConformance | AuditLayer::AdversarialAudit => {
            let is_swarm_subtask = core
                .store
                .get_orchestration_run(run_id)
                .ok()
                .flatten()
                .is_some_and(|r| {
                    r.strategy == OrchestrationStrategy::Swarm
                        || (core
                            .store
                            .get_orchestration_milestone(run_id, milestone_scope)
                            .ok()
                            .flatten()
                            .is_none()
                            && core
                                .store
                                .list_tasks_by_orchestration(run_id, None)
                                .unwrap_or_default()
                                .iter()
                                .any(|t| {
                                    t.local_task_id.as_deref() == Some(milestone_scope)
                                        || t.id == milestone_scope
                                }))
                });
            if is_swarm_subtask {
                swarm::submit_swarm_task_review_verdict(
                    core,
                    principal,
                    run_id,
                    milestone_scope,
                    layer,
                    approved,
                    summary,
                    findings,
                )
                .await
            } else {
                audit::submit_milestone_audit_verdict(
                    core,
                    principal,
                    run_id,
                    milestone_scope,
                    layer,
                    approved,
                    summary,
                    findings,
                )
                .await
            }
        }
    }
}

pub async fn dispatch_tick(core: &Arc<DaemonCore>, now: i64) {
    let Ok(_guard) = core.orchestration.dispatch_lock.try_lock() else {
        return;
    };
    Box::pin(boost::dispatch_boost_runs(core, now)).await;
    Box::pin(swarm::dispatch_swarm_runs(core, now)).await;
    Box::pin(teamwork::dispatch_teamwork_runs(core, now)).await;
}

pub async fn stall_monitor_tick(core: &Arc<DaemonCore>, now: i64) {
    Box::pin(swarm::stall_monitor_tick(core, now)).await;
    Box::pin(teamwork::quota_auto_wake_tick(core, now)).await;
    Box::pin(handoff_ops::rotation_wall_clock_tick(core, now)).await;
}

pub async fn reconcile_on_boot(
    store: &swarmoo_store::SwarmooStore,
    worktrees: &swarmoo_worktree::WorktreeManager,
    paths: &swarmoo_core::SwarmooPaths,
    now: i64,
) -> anyhow::Result<()> {
    teamwork::reconcile_on_boot(store, worktrees, paths, now).await
}

pub(crate) struct OrchSpawnParams {
    pub run_id: String,
    pub orchestration_run_id: String,
    pub milestone_id: Option<String>,
    pub milestone_scope: Option<String>,
    pub audit_attempt: Option<u32>,
    pub audit_layer: Option<AuditLayer>,
    pub generation: Option<u32>,
    pub handoff_id: Option<String>,
    pub project: Project,
    pub task: BlackboardTask,
    pub role: WorkerRunRole,
    pub read_only: bool,
    pub engine: EngineKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fallback_warning: Option<String>,
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub extra_read_dirs: Vec<PathBuf>,
    pub resume_session_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub attempt: u32,
    pub prompt: String,
    pub timeout: Option<Duration>,
    pub now: i64,
}

/// Shared deep launcher for all orchestration Workers (Boost, Challenger, Swarm).
/// Mints RAM-only `SWARMOO_WORKER_TOKEN`, persists `cli_session_id` immediately on
/// `SessionStarted`, streams under `tokio::select!` cancel/timeout preemption, revokes
/// token and signals reap completion AFTER `exit_status()`, and invokes `on_done`.
pub(crate) async fn spawn_orchestration_worker<F, Fut>(
    core: &Arc<DaemonCore>,
    params: OrchSpawnParams,
    on_done: F,
) -> Result<WorkerRunRecord, (String, String)>
where
    F: FnOnce(Arc<DaemonCore>, WorkerRunRecord, WorkerStreamOutcome, Duration) -> Fut
        + Send
        + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let explicit_bot_role = if params.read_only {
        BotRole::Reviewer
    } else {
        BotRole::Worker
    };
    let bundle: ResolvedCapabilityBundle = resolve_or_load_bundle(
        core,
        &params.project,
        &params.task,
        params.role,
        explicit_bot_role,
    )?;

    let orch_run = core
        .store
        .get_orchestration_run(&params.orchestration_run_id)
        .map_err(err_store)?;
    let needs_handoff = orch_run
        .as_ref()
        .is_some_and(|r| r.strategy == OrchestrationStrategy::Teamwork)
        && matches!(params.role, WorkerRunRole::Implementer | WorkerRunRole::Planner);

    let active_handoff = if let Some(ref hid) = params.handoff_id {
        let ho = core
            .store
            .get_generation_handoff(hid)
            .map_err(err_store)?
            .ok_or_else(|| {
                (
                    "handoff_validation_failed".into(),
                    format!("generation handoff not found: {hid}"),
                )
            })?;
        if let Some(ref r) = orch_run {
            handoff_ops::validate_handoff_against_run(core, r, &ho)?;
        }
        Some(ho)
    } else if needs_handoff
        && let Some(ref r) = orch_run
    {
        handoff_ops::load_and_validate_active_handoff(core, r)?
    } else {
        None
    };

    let effective_handoff_id = active_handoff
        .as_ref()
        .map(|h| h.id.clone())
        .or_else(|| params.handoff_id.clone());

    let budget_tokens = orch_run
        .as_ref()
        .map(|r| r.config.hot_memory_budget)
        .unwrap_or_else(|| core.config.lock().hot_token_budget)
        .max(1);
    let mut assignment_lines = vec![format!(
        "Orchestration {}: {}",
        params.orchestration_run_id, params.task.title
    )];
    let project_constraints = orch_run
        .as_ref()
        .map(|r| r.constraints.clone())
        .unwrap_or_default();
    let bb_pointers: Vec<String> = core
        .store
        .list_blackboard(&params.project.id, None)
        .unwrap_or_default()
        .into_iter()
        .take(8)
        .map(|e| format!("{}@v{}", e.key, e.version))
        .collect();

    let hot_context_body = if let Some(ref ho) = active_handoff {
        handoff_ops::compile_orch_hot_memory(
            &bundle,
            ho,
            params.milestone_id.as_deref(),
            assignment_lines,
            project_constraints,
            bb_pointers,
            budget_tokens,
        )?
    } else {
        if let Some(ref r) = orch_run {
            if !r.constraints.is_empty() {
                handoff_ops::validate_hot_budget_preflight(
                    &r.objective,
                    &r.constraints,
                    budget_tokens,
                )?;
                for c in &r.constraints {
                    assignment_lines.push(format!("Constraint: {c}"));
                }
            }
        }
        compile_hot_memory_from_store(
            &core.store,
            &params.project.id,
            &bundle,
            assignment_lines,
            budget_tokens,
        )
        .map_err(|e| ("memory_error".into(), e.to_string()))?
    };

    let profile_dir = core.paths.profile_dir(&params.run_id);
    let hot_context_path = profile_dir.join("hot_context.md");
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
    let shim_dir = if !params.read_only {
        let dir = core.paths.shim_dir(&params.run_id);
        let _ = generate_shims(&dir, &exe, &DEFAULT_SHIM_TOOLS);
        Some(dir)
    } else {
        None
    };

    let worker_token = core.worker_tokens.issue(WorkerTokenBinding {
        worker_run_id: params.run_id.clone(),
        role: params.role,
        read_only: params.read_only,
        run_id: Some(params.orchestration_run_id.clone()),
        milestone_scope: params.milestone_scope.clone(),
        audit_attempt: params.audit_attempt,
        layer: params.audit_layer,
        clean_profile_dir: if params.resume_session_id.is_none() {
            Some(profile_dir.clone())
        } else {
            None
        },
    });

    let plan = build_worker_launch_plan(&WorkerLaunchSpec {
        paths: core.paths.clone(),
        run_id: params.run_id.clone(),
        task_id: params.task.id.clone(),
        project_id: params.project.id.clone(),
        engine: params.engine,
        role: params.role,
        safety_mode: params.project.safety_mode,
        read_only: params.read_only,
        bundle_hash: bundle.bundle_hash.clone(),
        swarmoo_exe: exe,
        real_path: augmented_user_path(),
        shim_dir,
        worktree_path: params.worktree_path.clone(),
        extra_read_dirs: params.extra_read_dirs.clone(),
        model: params.model.clone(),
        effort: params.effort.clone(),
        hot_context_path,
        hot_context_body,
        prompt: params.prompt.clone(),
        resume_session_id: params.resume_session_id.clone(),
        orchestration_run_id: Some(params.orchestration_run_id.clone()),
        milestone_id: params.milestone_id.clone(),
        generation: params.generation,
        handoff_id: effective_handoff_id,
        worker_token: Some(worker_token.clone()),
    })
    .map_err(|e| {
        core.worker_tokens.revoke(&worker_token);
        ("adapter_error".into(), e.to_string())
    })?;

    let mut run = WorkerRunRecord {
        id: params.run_id.clone(),
        project_id: params.project.id.clone(),
        task_id: params.task.id.clone(),
        parent_run_id: params.parent_run_id,
        attempt: params.attempt,
        role: params.role,
        engine: params.engine,
        model: params.model,
        effort: params.effort,
        cli_session_id: params.resume_session_id,
        worktree_path: params.worktree_path,
        branch: params.branch,
        bundle_hash: bundle.bundle_hash,
        read_only: params.read_only,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: params.fallback_warning,
        error_summary: None,
        started_at: params.now,
        finished_at: None,
        orchestration_run_id: Some(params.orchestration_run_id.clone()),
        milestone_id: params.milestone_id,
        generation: params.generation,
    };

    core.store
        .upsert_worker_run(run.clone())
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::WorkerRunUpdated(run.clone()));

    let cancel_rx = core.scheduler.register_cancel(&params.run_id);
    let reap_tx = core.orchestration.register_reap_signal(&params.run_id);
    core.orchestration
        .touch_worker_activity(&params.run_id, params.now);

    let mut handle = match core
        .worker_backend
        .spawn(&params.run_id, params.engine, plan)
        .await
    {
        Ok(h) => h,
        Err(err) => {
            core.worker_tokens.revoke(&worker_token);
            let _ = reap_tx.send(true);
            core.orchestration
                .reap_watchers
                .lock()
                .remove(&params.run_id);
            core.orchestration
                .active_worker_activity
                .lock()
                .remove(&params.run_id);
            let msg = redact_secrets(&err.to_string());
            run.status = WorkerRunStatus::Failed;
            run.error_summary = Some(msg.clone());
            run.finished_at = Some(core.now_utc_ts());
            let _ = core.store.upsert_worker_run(run.clone()).await;
            core.emit_event(IpcEvent::WorkerRunUpdated(run));
            return Err(("worker_spawn_error".into(), msg));
        }
    };

    let ret_run = run.clone();
    let reap_id = ret_run.id.clone();
    let core_task = Arc::clone(core);
    let timeout = params.timeout;
    tokio::spawn(async move {
        let _reap_guard = ReapGuard::new(Arc::clone(&core_task), reap_id, reap_tx);
        let start = Instant::now();
        let outcome = consume_worker_stream(&mut *handle, cancel_rx, timeout, |ev| {
            let core_ev = Arc::clone(&core_task);
            let run_id_ev = run.id.clone();
            let now_ev = core_ev.now_utc_ts();
            core_ev
                .orchestration
                .touch_worker_activity(&run_id_ev, now_ev);
            let maybe_session_update = match &ev {
                WorkerStreamEvent::SessionStarted { cli_session_id } => {
                    run.cli_session_id = Some(cli_session_id.clone());
                    Some(run.clone())
                }
                _ => None,
            };
            async move {
                if let Some(updated) = maybe_session_update {
                    let _ = core_ev.store.upsert_worker_run(updated.clone()).await;
                    core_ev.emit_event(IpcEvent::WorkerRunUpdated(updated));
                }
            }
        })
        .await;

        core_task.worker_tokens.revoke(&worker_token);
        core_task
            .orchestration
            .active_worker_activity
            .lock()
            .remove(&run.id);
        let _ = core_task.scheduler.take_cancel(&run.id);

        if let Some(ref sid) = outcome.cli_session_id {
            run.cli_session_id = Some(sid.clone());
        }
        run.input_tokens = outcome.input_tokens;
        run.output_tokens = outcome.output_tokens;
        run.exit_code = outcome.exit_status.exit_code;
        run.finished_at = Some(core_task.now_utc_ts());
        run.error_summary = outcome.error_summary.as_deref().map(redact_secrets);
        run.status = if outcome.exit_status.cancelled || outcome.cancelled || outcome.timed_out {
            WorkerRunStatus::Cancelled
        } else if outcome.saw_rate_limit {
            WorkerRunStatus::RateLimited
        } else if outcome.exit_status.exit_code == Some(0) {
            WorkerRunStatus::Succeeded
        } else {
            WorkerRunStatus::Failed
        };
        let _ = core_task.store.upsert_worker_run(run.clone()).await;
        core_task.emit_event(IpcEvent::WorkerRunUpdated(run.clone()));

        if let Some(orch_id) = run.orchestration_run_id.clone() {
            let _ = core_task
                .store
                .add_orchestration_run_tokens(
                    orch_id,
                    run.input_tokens,
                    run.output_tokens,
                    core_task.now_utc_ts(),
                )
                .await;
        }

        on_done(Arc::clone(&core_task), run, outcome, start.elapsed()).await;
    });

    Ok(ret_run)
}

pub(crate) async fn post_orch_inbox(
    core: &Arc<DaemonCore>,
    project_id: &str,
    category: InboxCategory,
    payload: serde_json::Value,
) {
    post_user_inbox(core, project_id, category, payload).await;
}

/// Checks if a Git repository is clean of uncommitted changes; commits if dirty (child worktree only).
pub(crate) fn commit_if_dirty_child(wt_path: &Path, label: &str) -> Result<String, (String, String)> {
    scheduler::auto_commit_worktree_changes(wt_path, label)?;
    let out = run_git(Some(wt_path), &["rev-parse", "HEAD"])
        .map_err(|e| ("git_error".into(), e.to_string()))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn is_git_project_ready(project: &Project) -> bool {
    is_git_worktree_project(&project.primary_repo_path)
}

pub(crate) fn budget_stop_reason(
    config: &OrchestrationConfig,
    total_input: u64,
    total_output: u64,
    created_at: i64,
    now: i64,
) -> Option<swarmoo_core::StopReason> {
    if let Some(max_tok) = config.max_total_tokens
        && total_input.saturating_add(total_output) >= max_tok
    {
        return Some(swarmoo_core::StopReason::TokenBudgetExceeded);
    }
    if let Some(max_secs) = config.max_total_wall_clock_secs
        && now.saturating_sub(created_at) as u64 >= max_secs
    {
        return Some(swarmoo_core::StopReason::WallClockBudgetExceeded);
    }
    None
}

/// Routes pending orchestration User Inbox cards into atomic SQLite savepoint callbacks.
pub(crate) async fn try_resolve_orchestration_inbox(
    core: &Arc<DaemonCore>,
    item: &InboxItem,
    approved: bool,
    note: Option<&str>,
) -> Result<Option<InboxItem>, (String, String)> {
    if item.status != InboxStatus::Pending {
        return Ok(None);
    }
    let Ok(payload) = serde_json::from_str::<Value>(&item.payload_json) else {
        return Ok(None);
    };
    let kind = payload.get("kind").and_then(Value::as_str);
    let now = core.now_utc_ts();

    match kind {
        Some("orchestration_plan_approval") => {
            let Some(run_id) = payload.get("run_id").and_then(Value::as_str) else {
                return Ok(None);
            };
            let Some(run) = core.store.get_orchestration_run(run_id).map_err(err_store)? else {
                return Err((
                    "not_found".into(),
                    format!("orchestration run not found: {run_id}"),
                ));
            };
            if run.status != OrchestrationRunStatus::AwaitingPlanApproval {
                return Err((
                    "invalid_state_transition".into(),
                    format!(
                        "orchestration run {run_id} is not awaiting plan approval (status={:?})",
                        run.status
                    ),
                ));
            }
            let pending_ratchets = core
                .store
                .list_proposed_ratchets(run_id, Some(ProposedRatchetStatus::PendingApproval))
                .unwrap_or_default();
            let next_status = if !approved {
                OrchestrationRunStatus::Planning
            } else if !pending_ratchets.is_empty() {
                OrchestrationRunStatus::Paused
            } else {
                OrchestrationRunStatus::Running
            };
            let inbox_status = if approved {
                InboxStatus::Approved
            } else {
                InboxStatus::Rejected
            };
            let resolved = core
                .store
                .approve_plan_and_resolve_inbox(
                    run_id,
                    Vec::new(),
                    next_status,
                    approved,
                    Some(item.id.clone()),
                    inbox_status,
                    note.map(str::to_string),
                    now,
                )
                .await
                .map_err(err_store)?
                .ok_or_else(|| {
                    ("not_found".into(), format!("inbox item not found: {}", item.id))
                })?;

            if let Ok(Some(mut run_upd)) = core.store.get_orchestration_run(run_id) {
                let mut cursor = run_upd
                    .paused_cursor_json
                    .clone()
                    .unwrap_or_else(|| serde_json::json!({}));
                cursor["plan_approved"] = serde_json::json!(approved);
                run_upd.paused_cursor_json = Some(cursor);
                if approved && !pending_ratchets.is_empty() {
                    run_upd.status = OrchestrationRunStatus::Paused;
                    run_upd.paused_from_status = Some(OrchestrationRunStatus::Running);
                    run_upd.pause_reason = Some(swarmoo_core::PauseReason::PendingRatchetApproval);
                }
                run_upd.updated_at = now;
                let _ = core.store.upsert_orchestration_run(run_upd).await;
            }
            if !approved
                && let Ok(existing_ms) = core.store.list_orchestration_milestones(run_id)
            {
                for mut ms in existing_ms {
                    if ms.status != swarmoo_core::MilestoneStatus::Completed
                        && ms.status != swarmoo_core::MilestoneStatus::Cancelled
                    {
                        ms.status = swarmoo_core::MilestoneStatus::Cancelled;
                        ms.updated_at = now;
                        let _ = core.store.upsert_orchestration_milestone(ms).await;
                    }
                }
            }
            if let Ok(Some(detail)) = core.store.get_orchestration_run_detail(run_id, None) {
                core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
            }
            core.notify_scheduler();
            Ok(Some(resolved))
        }
        Some("proposed_ratchet_approval") => {
            let Some(ratchet_id) = payload.get("proposed_ratchet_id").and_then(Value::as_str)
            else {
                return Ok(None);
            };
            let next_status = if approved {
                ProposedRatchetStatus::Approved
            } else {
                ProposedRatchetStatus::Rejected
            };
            let (ratchet, resolved_opt) = core
                .store
                .resolve_proposed_ratchet_and_inbox(
                    ratchet_id,
                    next_status,
                    "human",
                    now,
                    approved,
                    note.map(str::to_string),
                )
                .await
                .map_err(err_store)?;
            let Some(resolved) = resolved_opt else {
                return Ok(None);
            };
            if let Some(run_id) = payload.get("run_id").and_then(Value::as_str) {
                if approved {
                    let mut g = core.orchestration.teamwork_runtime.lock();
                    if let Some(rt) = g.get_mut(run_id) {
                        rt.approved_ratchets.push(ratchet.ratchet);
                    }
                }
                let remaining = core
                    .store
                    .list_proposed_ratchets(run_id, Some(ProposedRatchetStatus::PendingApproval))
                    .unwrap_or_default();
                if remaining.is_empty()
                    && let Ok(Some(mut run_upd)) = core.store.get_orchestration_run(run_id)
                    && run_upd.status == OrchestrationRunStatus::Paused
                    && run_upd.pause_reason == Some(swarmoo_core::PauseReason::PendingRatchetApproval)
                {
                    run_upd.status = run_upd
                        .paused_from_status
                        .take()
                        .unwrap_or(OrchestrationRunStatus::Running);
                    run_upd.pause_reason = None;
                    run_upd.updated_at = now;
                    let _ = core.store.upsert_orchestration_run(run_upd).await;
                }
                if let Ok(Some(detail)) = core.store.get_orchestration_run_detail(run_id, None) {
                    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
                }
                core.notify_scheduler();
            }
            Ok(Some(resolved))
        }
        _ => Ok(None),
    }
}
