use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};
use swarmoo_capabilities::{CapabilityError, ResolveBundleRequest};
use swarmoo_cli_adapter::{WorkerLaunchSpec, WorkerStreamEvent, build_worker_launch_plan};
use swarmoo_core::{
    BlackboardTask, BotRole, EngineKind, FindingAdjudication,
    InboxCategory, InboxItem, InboxScope, InboxStatus, IpcEvent, ModelSlot,
    ModelTieringConfig, PRIORITY_HUMAN, PowEvidence, Project, QuotaSnapshot, RatchetResult,
    ResolvedCapabilityBundle, ReviewFinding, ReviewReport, ReviewSeverity, RiskLane,
    ScopeLeaseRecord, TaskExecutionMode, TaskSpec, TaskStatus, WorkerRunRecord, WorkerRunRole,
    WorkerRunStatus, ops::validate_review_findings, redact_secrets,
};
use swarmoo_memory::compile_hot_memory_from_store;
use swarmoo_quota::resolve_slot_for_engine;
use swarmoo_store::issue_canonical_task_id;
use swarmoo_worktree::{
    DEFAULT_SHIM_TOOLS, WorktreeCreateOptions, WorkspaceConfig, bootstrap_workspace,
    generate_shims, run_git, safe_git_command,
};
use uuid::Uuid;

use crate::core::{DaemonCore, augmented_user_path, err_store};
use crate::lease::{ScopeLeaseTable, normalize_scope};
use crate::orchestrator::auth::WorkerTokenBinding;
use crate::ratchet::{FileSnapshot, SkillScriptTrustEntry, SkillScriptTrustMap};
use crate::worker_runner::{WorkerLogProjector, consume_worker_stream};

const MAX_PROJECTOR_RING: usize = 32;
const WORKER_TERMINAL_COLS: u16 = 120;
const WORKER_TERMINAL_ROWS: u16 = 36;
const WORKER_TERMINAL_SCROLLBACK: usize = 4_000;
const COLD_RESUME_SECS: u64 = 5;
const REVIEW_REWORK_HARD_CAP: u32 = 2;
const RATCHET_REPAIR_HARD_CAP: u32 = 2;
const ENGINE_TIE_BREAK: [EngineKind; 3] = [
    EngineKind::ClaudeCode,
    EngineKind::Codex,
    EngineKind::Agy,
];

pub trait CliInventoryProbe: Send + Sync {
    fn installed_engines(&self) -> BTreeSet<EngineKind>;
}

/// Probes `PATH` and standard macOS/Unix user bins for installed Tier-1 headless CLIs.
#[derive(Debug, Default, Clone)]
pub struct OsCliProbe;

impl CliInventoryProbe for OsCliProbe {
    fn installed_engines(&self) -> BTreeSet<EngineKind> {
        let search_path = augmented_user_path();
        let mut out = BTreeSet::new();
        for engine in ENGINE_TIE_BREAK {
            let bin = match engine {
                EngineKind::ClaudeCode => "claude",
                EngineKind::Codex => "codex",
                EngineKind::Agy => "agy",
                _ => continue,
            };
            if std::env::split_paths(&search_path).any(|dir| {
                let candidate = dir.join(bin);
                candidate.is_file()
            }) {
                out.insert(engine);
            }
        }
        out
    }
}

/// Deterministic test adapter simulating 1-, 2-, or 3-engine hosts.
#[derive(Debug, Clone)]
pub struct StaticCliProbe {
    engines: Arc<Mutex<BTreeSet<EngineKind>>>,
}

impl StaticCliProbe {
    pub fn new(engines: impl IntoIterator<Item = EngineKind>) -> Self {
        Self {
            engines: Arc::new(Mutex::new(engines.into_iter().collect())),
        }
    }

    pub fn set_engines(&self, engines: impl IntoIterator<Item = EngineKind>) {
        *self.engines.lock() = engines.into_iter().collect();
    }
}

impl Default for StaticCliProbe {
    fn default() -> Self {
        Self::new(ENGINE_TIE_BREAK)
    }
}

impl CliInventoryProbe for StaticCliProbe {
    fn installed_engines(&self) -> BTreeSet<EngineKind> {
        self.engines.lock().clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RaceRouteError {
    NoEnginesAvailable,
    NeedConfirmSingleEngine(EngineKind),
}

pub struct EngineRouter;

impl EngineRouter {
    pub fn available_candidates(
        installed: &BTreeSet<EngineKind>,
        quota: &QuotaSnapshot,
    ) -> Vec<EngineKind> {
        let mut out: Vec<EngineKind> = installed
            .iter()
            .copied()
            .filter(|e| e.is_tier1() && !quota.blocked_engines.contains(e))
            .collect();
        out.sort_by(|a, b| {
            let qa = best_remaining_pct(quota, *a);
            let qb = best_remaining_pct(quota, *b);
            qb.total_cmp(&qa)
                .then_with(|| tie_rank(*a).cmp(&tie_rank(*b)))
        });
        out
    }

    pub fn select_implementer(
        candidates: &[EngineKind],
        tiering: &ModelTieringConfig,
    ) -> Option<(EngineKind, Option<String>, Option<String>)> {
        if candidates.is_empty() {
            return None;
        }
        let engine = candidates
            .iter()
            .copied()
            .find(|e| tiering.coder.engine_models.contains_key(e))
            .unwrap_or(candidates[0]);
        let (model, effort) = resolve_model_and_effort(tiering, ModelSlot::Coder, engine);
        Some((engine, model, effort))
    }

    pub fn select_reviewer(
        candidates: &[EngineKind],
        implementer_engine: EngineKind,
        tiering: &ModelTieringConfig,
    ) -> Option<(EngineKind, Option<String>, Option<String>, Option<String>)> {
        if candidates.is_empty() {
            return None;
        }
        let diverse: Vec<EngineKind> = candidates
            .iter()
            .copied()
            .filter(|&e| e != implementer_engine)
            .collect();
        let (engine, warning) = if !diverse.is_empty() {
            let chosen = diverse
                .iter()
                .copied()
                .find(|e| tiering.reviewer.engine_models.contains_key(e))
                .unwrap_or(diverse[0]);
            (chosen, None)
        } else {
            let chosen = candidates[0];
            (
                chosen,
                Some(format!(
                    "single_engine_host: reviewer fell back to {}",
                    engine_slug(chosen)
                )),
            )
        };
        let (model, effort) = resolve_model_and_effort(tiering, ModelSlot::Reviewer, engine);
        Some((engine, model, effort, warning))
    }

    pub fn select_race_engines(
        candidates: &[EngineKind],
        preferred: &[EngineKind],
    ) -> Result<(EngineKind, EngineKind), RaceRouteError> {
        if candidates.is_empty() {
            return Err(RaceRouteError::NoEnginesAvailable);
        }
        if candidates.len() == 1 {
            return Err(RaceRouteError::NeedConfirmSingleEngine(candidates[0]));
        }
        let mut chosen = Vec::with_capacity(2);
        for &eng in preferred {
            if candidates.contains(&eng) && !chosen.contains(&eng) {
                chosen.push(eng);
                if chosen.len() == 2 {
                    break;
                }
            }
        }
        for &eng in candidates {
            if !chosen.contains(&eng) {
                chosen.push(eng);
                if chosen.len() == 2 {
                    break;
                }
            }
        }
        Ok((chosen[0], chosen[1]))
    }

    pub fn select_final_reviewer(
        candidates: &[EngineKind],
        cand_a: EngineKind,
        cand_b: EngineKind,
        tiering: &ModelTieringConfig,
    ) -> Option<(EngineKind, Option<String>, Option<String>, Option<String>)> {
        if candidates.is_empty() {
            return None;
        }
        let third: Vec<EngineKind> = candidates
            .iter()
            .copied()
            .filter(|&e| e != cand_a && e != cand_b)
            .collect();
        let (engine, warning) = if !third.is_empty() {
            (third[0], None)
        } else {
            let chosen = candidates[0];
            (
                chosen,
                Some(format!(
                    "final_reviewer_shared_engine: {}",
                    engine_slug(chosen)
                )),
            )
        };
        let (model, effort) = resolve_model_and_effort(tiering, ModelSlot::Reviewer, engine);
        Some((engine, model, effort, warning))
    }
}

fn best_remaining_pct(quota: &QuotaSnapshot, engine: EngineKind) -> f32 {
    quota
        .windows
        .iter()
        .filter(|w| w.engine == engine && !w.rate_limited)
        .map(|w| w.remaining_pct)
        .fold(100.0_f32, f32::min)
}

fn tie_rank(engine: EngineKind) -> u8 {
    match engine {
        EngineKind::ClaudeCode => 0,
        EngineKind::Codex => 1,
        EngineKind::Agy => 2,
        _ => 3,
    }
}

fn engine_slug(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::ClaudeCode => "claude_code",
        EngineKind::Codex => "codex",
        EngineKind::Agy => "agy",
        EngineKind::OpenCode => "opencode",
        EngineKind::Pi => "pi",
        EngineKind::DshTui => "dsh_tui",
    }
}

pub(crate) fn resolve_model_and_effort_pub(
    tiering: &ModelTieringConfig,
    slot: ModelSlot,
    engine: EngineKind,
) -> (Option<String>, Option<String>) {
    resolve_model_and_effort(tiering, slot, engine)
}

fn resolve_model_and_effort(
    tiering: &ModelTieringConfig,
    slot: ModelSlot,
    engine: EngineKind,
) -> (Option<String>, Option<String>) {
    match resolve_slot_for_engine(tiering, slot, engine) {
        Ok(res) => {
            let model = (!res.model.trim().is_empty()).then_some(res.model);
            (model, res.effort)
        }
        Err(_) => (None, None),
    }
}

struct WorkerProjectorRing {
    order: VecDeque<String>,
    map: HashMap<String, WorkerLogProjector>,
}

impl Default for WorkerProjectorRing {
    fn default() -> Self {
        Self {
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }
}

impl WorkerProjectorRing {
    fn ensure(&mut self, run_id: &str, task_id: &str) -> &mut WorkerLogProjector {
        if !self.map.contains_key(run_id) {
            if self.order.len() >= MAX_PROJECTOR_RING
                && let Some(evicted) = self.order.pop_front()
            {
                self.map.remove(&evicted);
            }
            self.order.push_back(run_id.to_string());
            self.map.insert(
                run_id.to_string(),
                WorkerLogProjector::new(
                    run_id,
                    task_id,
                    WORKER_TERMINAL_COLS,
                    WORKER_TERMINAL_ROWS,
                    WORKER_TERMINAL_SCROLLBACK,
                ),
            );
        }
        self.map.get_mut(run_id).expect("projector inserted")
    }

    fn snapshot(&self, run_id: &str) -> Option<IpcEvent> {
        self.map.get(run_id).map(WorkerLogProjector::snapshot_event)
    }

    fn plain_screen(&self, run_id: &str) -> Option<String> {
        self.map.get(run_id).map(WorkerLogProjector::plain_screen)
    }
}

#[derive(Default)]
struct RaceCandidateEval {
    passed_ratchets: bool,
    results: Vec<RatchetResult>,
    diff_stat: String,
    untrusted_skill_id: Option<String>,
}

pub struct Scheduler {
    pub(crate) leases: Mutex<ScopeLeaseTable>,
    projectors: Mutex<WorkerProjectorRing>,
    active_cancels: Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>,
    next_attempt_epoch: AtomicU64,
    pre_snapshots: Mutex<HashMap<String, FileSnapshot>>,
    pending_repair_prompts: Mutex<HashMap<String, String>>,
    pending_race_eval: Mutex<HashMap<String, BTreeMap<String, RaceCandidateEval>>>,
    ratcheting_tasks: Mutex<HashSet<String>>,
    user_cancelled_tasks: Mutex<HashSet<String>>,
    dispatch_lock: tokio::sync::Mutex<()>,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    pub fn new() -> Self {
        Self {
            leases: Mutex::new(ScopeLeaseTable::new()),
            projectors: Mutex::new(WorkerProjectorRing::default()),
            active_cancels: Mutex::new(HashMap::new()),
            next_attempt_epoch: AtomicU64::new(1),
            pre_snapshots: Mutex::new(HashMap::new()),
            pending_repair_prompts: Mutex::new(HashMap::new()),
            pending_race_eval: Mutex::new(HashMap::new()),
            ratcheting_tasks: Mutex::new(HashSet::new()),
            user_cancelled_tasks: Mutex::new(HashSet::new()),
            dispatch_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn next_attempt_epoch(&self) -> u64 {
        self.next_attempt_epoch.fetch_add(1, Ordering::Relaxed)
    }

    pub fn register_cancel(&self, run_id: &str) -> tokio::sync::watch::Receiver<bool> {
        let (tx, rx) = tokio::sync::watch::channel(false);
        self.active_cancels.lock().insert(run_id.to_string(), tx);
        rx
    }

    pub(crate) fn take_cancel(&self, run_id: &str) -> Option<tokio::sync::watch::Sender<bool>> {
        self.active_cancels.lock().remove(run_id)
    }

    pub fn hydrate_leases(&self, records: Vec<ScopeLeaseRecord>) {
        self.leases.lock().hydrate(records);
    }

    pub fn list_leases(&self, project_id: Option<&str>) -> Vec<ScopeLeaseRecord> {
        let g = self.leases.lock();
        match project_id {
            Some(pid) => g.list_for_project(pid),
            None => g.list_all(),
        }
    }

    pub fn worker_snapshot_event(&self, run_id: &str) -> Option<IpcEvent> {
        self.projectors.lock().snapshot(run_id)
    }

    pub fn worker_plain_screen(&self, run_id: &str) -> Option<String> {
        self.projectors.lock().plain_screen(run_id)
    }

    pub fn active_run_count(&self) -> usize {
        self.active_cancels.lock().len()
    }

    pub fn request_cancel(&self, run_id: &str) -> bool {
        if let Some(tx) = self.active_cancels.lock().get(run_id) {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    pub fn cancel_all(&self) {
        for tx in self.active_cancels.lock().values() {
            let _ = tx.send(true);
        }
    }
}

pub(crate) fn is_git_repository(path: &Path) -> bool {
    path.is_dir() && path.ancestors().any(|dir| dir.join(".git").exists())
}

pub(crate) fn has_git_head_commit(path: &Path) -> bool {
    is_git_repository(path)
        && safe_git_command(Some(path))
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .is_ok_and(|o| o.status.success())
}

pub(crate) fn is_git_worktree_project(path: &Path) -> bool {
    is_git_repository(path) && has_git_head_commit(path)
}

fn validate_write_allowlist(patterns: &[String]) -> Result<Vec<String>, (String, String)> {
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
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err((
                "invalid_write_allowlist".into(),
                format!("write_allowlist entry must not contain '..': {raw}"),
            ));
        }
        let cleaned = trimmed
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        if !cleaned.is_empty() {
            normalized.push(cleaned);
        }
    }
    Ok(normalized)
}

fn detect_dag_cycle(
    candidate_id: &str,
    candidate_deps: &[String],
    existing: &[BlackboardTask],
) -> Result<(), (String, String)> {
    let mut existing_ids: HashSet<&str> = existing.iter().map(|t| t.id.as_str()).collect();
    existing_ids.insert(candidate_id);

    for dep in candidate_deps {
        if dep == candidate_id {
            return Err((
                "invalid_dag_cycle".into(),
                format!("cycle detected: {candidate_id} -> {candidate_id}"),
            ));
        }
        if !existing_ids.contains(dep.as_str()) {
            return Err((
                "unknown_dependency".into(),
                format!("unknown dependency task id: {dep}"),
            ));
        }
    }

    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in existing {
        adj.insert(task.id.clone(), task.deps.clone());
    }
    adj.insert(candidate_id.to_string(), candidate_deps.to_vec());

    // 0 = unvisited, 1 = visiting, 2 = done
    let mut color: HashMap<String, u8> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();

    fn dfs(
        node: &str,
        adj: &BTreeMap<String, Vec<String>>,
        color: &mut HashMap<String, u8>,
        stack: &mut Vec<String>,
    ) -> Option<String> {
        color.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(deps) = adj.get(node) {
            for dep in deps {
                match color.get(dep.as_str()).copied().unwrap_or(0) {
                    1 => {
                        let start = stack.iter().position(|n| n == dep).unwrap_or(0);
                        let mut cycle = stack[start..].to_vec();
                        cycle.push(dep.clone());
                        return Some(cycle.join(" -> "));
                    }
                    0 => {
                        if let Some(found) = dfs(dep, adj, color, stack) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        color.insert(node.to_string(), 2);
        None
    }

    for node in adj.keys() {
        if color.get(node.as_str()).copied().unwrap_or(0) == 0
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

fn ensure_legacy_task(task: &BlackboardTask) -> Result<(), (String, String)> {
    if let Some(ref run_id) = task.orchestration_run_id {
        return Err((
            "managed_by_orchestration".into(),
            format!(
                "task '{}' is managed by orchestration run '{run_id}'",
                task.id
            ),
        ));
    }
    Ok(())
}

pub(crate) async fn upsert_task(
    core: &Arc<DaemonCore>,
    spec: TaskSpec,
) -> Result<BlackboardTask, (String, String)> {
    let project = core
        .store
        .get_project(&spec.project_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("project not found: {}", spec.project_id),
            )
        })?;

    let id = spec
        .id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(issue_canonical_task_id);
    let write_allowlist = validate_write_allowlist(&spec.write_allowlist)?;
    let scope = normalize_scope(spec.scope.as_deref().unwrap_or("repo-root"));

    if spec.lane == RiskLane::Full {
        let Some(spec_key) = spec.spec_key.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Err((
                "spec_required_for_full_lane".into(),
                "RiskLane::Full requires spec_key pointing to an existing Project Blackboard entry".into(),
            ));
        };
        let ns = swarmoo_store::project_namespace(&project.id);
        if core
            .store
            .get_blackboard(&ns, spec_key)
            .map_err(err_store)?
            .is_none()
        {
            return Err((
                "spec_required_for_full_lane".into(),
                format!("spec_key '{spec_key}' does not exist in namespace '{ns}'"),
            ));
        }
    }

    if spec.execution_mode == TaskExecutionMode::Race
        && !is_git_worktree_project(&project.primary_repo_path)
    {
        return Err((
            "race_requires_git_repo_with_head".into(),
            "Race execution mode requires a Git repository with at least one commit".into(),
        ));
    }

    let existing_tasks = core
        .store
        .list_tasks(Some(&project.id))
        .map_err(err_store)?;
    detect_dag_cycle(&id, &spec.deps, &existing_tasks)?;

    let deps_done = spec.deps.iter().all(|dep_id| {
        existing_tasks
            .iter()
            .find(|t| &t.id == dep_id)
            .is_some_and(|t| t.status == TaskStatus::Done)
    });

    let prev = existing_tasks.iter().find(|t| t.id == id);
    if let Some(prev_task) = prev {
        ensure_legacy_task(prev_task)?;
    }

    // Worker tokens are blocked upstream in `orchestrator::auth::authorize_request`.
    // Legacy Human callers may omit `actor_id` (`None`), while an explicitly supplied blank or
    // non-human/non-admin `actor_id` cannot attach, edit, or clear task ratchets.
    let ratchets_touched = !spec.ratchets.is_empty()
        || prev.is_some_and(|t| t.ratchets != spec.ratchets);
    if ratchets_touched && let Some(raw_actor) = spec.actor_id.as_deref() {
        let actor = raw_actor.trim();
        let is_authorized = actor == "human"
            || (!actor.is_empty()
                && core
                    .store
                    .get_bot(actor)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.role == BotRole::Admin));
        if !is_authorized {
            return Err((
                "untrusted_ratchet_origin".into(),
                "only Human or Admin may attach or modify custom task ratchets".into(),
            ));
        }
    }
    let mut status = spec
        .status
        .or_else(|| prev.map(|t| t.status))
        .unwrap_or(TaskStatus::Pending);
    if !deps_done {
        status = TaskStatus::Blocked;
    } else if status == TaskStatus::Blocked && spec.status.is_none() {
        status = TaskStatus::Pending;
    }

    let task = BlackboardTask {
        id,
        project_id: project.id,
        swarm_id: spec.swarm_id,
        title: spec.title,
        description: spec.description,
        deps: spec.deps,
        lane: spec.lane,
        execution_mode: spec.execution_mode,
        scope,
        write_allowlist,
        scenarios: spec.scenarios,
        prompt_override: spec.prompt_override,
        skill_ops: spec.skill_ops,
        ratchets: spec.ratchets,
        spec_key: spec.spec_key,
        race_engines: spec.race_engines,
        active_run_ids: prev.map(|t| t.active_run_ids.clone()).unwrap_or_default(),
        winner_run_id: prev.and_then(|t| t.winner_run_id.clone()),
        resolved_bundle_hash: prev.and_then(|t| t.resolved_bundle_hash.clone()),
        assignee_bot_id: spec.assignee_bot_id,
        branch: spec.branch.or_else(|| prev.and_then(|t| t.branch.clone())),
        status,
        pow_status: prev.and_then(|t| t.pow_status.clone()),
        pow_evidence_json: prev.and_then(|t| t.pow_evidence_json.clone()),
        review_rounds: prev.map(|t| t.review_rounds).unwrap_or(0),
        ratchet_attempts: prev.map(|t| t.ratchet_attempts).unwrap_or(0),
        review_reports: prev.map(|t| t.review_reports.clone()).unwrap_or_default(),
        orchestration_run_id: prev.and_then(|t| t.orchestration_run_id.clone()),
        milestone_id: prev.and_then(|t| t.milestone_id.clone()),
        local_task_id: prev.and_then(|t| t.local_task_id.clone()),
        criteria: prev.map(|t| t.criteria.clone()).unwrap_or_default(),
    };

    core.scheduler.user_cancelled_tasks.lock().remove(&task.id);
    core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    core.notify_scheduler();
    Ok(task)
}

pub(crate) async fn cancel_task(
    core: &Arc<DaemonCore>,
    task_id: &str,
) -> Result<BlackboardTask, (String, String)> {
    let mut task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;
    if task.status == TaskStatus::Done {
        return Err(("conflict".into(), format!("task already done: {task_id}")));
    }
    core.scheduler
        .user_cancelled_tasks
        .lock()
        .insert(task_id.to_string());
    cancel_active_runs_for_task(core, &task);
    core.scheduler.pending_repair_prompts.lock().remove(task_id);
    core.scheduler.pending_race_eval.lock().remove(task_id);
    task.active_run_ids.clear();
    task.status = TaskStatus::Escalated;
    task.pow_status = Some("cancelled".into());
    core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    release_task_lease(core, task_id).await;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    core.notify_scheduler();
    Ok(task)
}

pub(crate) async fn delete_task(
    core: &Arc<DaemonCore>,
    task_id: &str,
) -> Result<(), (String, String)> {
    let task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;
    core.scheduler
        .user_cancelled_tasks
        .lock()
        .insert(task_id.to_string());
    cancel_active_runs_for_task(core, &task);
    core.scheduler.pending_repair_prompts.lock().remove(task_id);
    core.scheduler.pending_race_eval.lock().remove(task_id);
    release_task_lease(core, task_id).await;
    if task.assignee_bot_id.is_none()
        && let Ok(Some(project)) = core.store.get_project(&task.project_id)
        && is_git_worktree_project(&project.primary_repo_path)
    {
        let mut torn = HashSet::new();
        for run in core
            .store
            .list_worker_runs(None, Some(task_id), None, None)
            .unwrap_or_default()
        {
            if run.worktree_path != project.primary_repo_path
                && run.worktree_path.exists()
                && torn.insert(run.worktree_path.clone())
            {
                let _ =
                    core.worktrees
                        .teardown(&project.primary_repo_path, &run.worktree_path, true);
            }
        }
    }
    core.store.delete_task(task_id).await.map_err(err_store)?;
    core.notify_scheduler();
    Ok(())
}

fn cancel_active_runs_for_task(core: &DaemonCore, task: &BlackboardTask) {
    for run_id in &task.active_run_ids {
        core.scheduler.request_cancel(run_id);
    }
    if let Ok(runs) = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
    {
        for run in runs {
            if matches!(run.status, WorkerRunStatus::Queued | WorkerRunStatus::Running) {
                core.scheduler.request_cancel(&run.id);
            }
        }
    }
}

pub(crate) async fn submit_task_pow(
    core: &Arc<DaemonCore>,
    task_id: &str,
    pow: PowEvidence,
) -> Result<BlackboardTask, (String, String)> {
    let mut task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;

    let mut merged = task
        .pow_evidence_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<PowEvidence>(raw).ok())
        .unwrap_or(PowEvidence {
            commands: Vec::new(),
            diff_stat: String::new(),
            notes: None,
            ratchets: Vec::new(),
        });
    merged.commands = pow.commands;
    merged.diff_stat = pow.diff_stat;
    merged.notes = pow.notes;
    // Never accept worker-supplied daemon ratchets as authoritative.
    task.pow_evidence_json = Some(serde_json::to_string(&merged).map_err(|e| ("serde_error".into(), e.to_string()))?);
    task.pow_status = Some("submitted".into());

    // Track-2 headless tasks keep status unchanged (metadata-only);
    // Track-1 resident PTY bot tasks advance InProgress -> Ratcheting (never bypass Ratchets).
    if task.assignee_bot_id.is_some() && task.status == TaskStatus::InProgress {
        task.status = TaskStatus::Ratcheting;
    }

    core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    core.notify_scheduler();
    Ok(task)
}

pub(crate) async fn submit_task_review(
    core: &Arc<DaemonCore>,
    task_id: &str,
    reviewer_id: Option<String>,
    winner_candidate: Option<String>,
    summary: String,
    mut findings: Vec<ReviewFinding>,
) -> Result<BlackboardTask, (String, String)> {
    validate_review_findings(&findings)
        .map_err(|msg| ("invalid_blocker_finding".into(), msg))?;

    let mut task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;

    for f in &mut findings {
        if f.severity == ReviewSeverity::Blocker && f.adjudication.is_none() {
            f.adjudication = Some(FindingAdjudication::Accept);
        }
    }

    let is_race =
        task.execution_mode == TaskExecutionMode::Race || task.status == TaskStatus::RaceJudging;
    let active_blockers = count_active_blockers(&findings);
    let effective_approved =
        active_blockers == 0 && (!is_race || winner_candidate.is_some() || task.winner_run_id.is_some());

    if task.status == TaskStatus::Done {
        if effective_approved {
            return Ok(task);
        }
        return Err(("conflict".into(), format!("task {task_id} is already done")));
    }

    if !matches!(
        task.status,
        TaskStatus::ReadyForReview | TaskStatus::Reviewing | TaskStatus::RaceJudging
    ) {
        return Err((
            "conflict".into(),
            format!("task {task_id} cannot be reviewed in status {:?}", task.status),
        ));
    }

    let reviewer_run_id = reviewer_id.clone().unwrap_or_else(|| "manual".into());
    let reviewer_engine = reviewer_id
        .as_deref()
        .and_then(|rid| core.store.get_worker_run(rid).ok().flatten())
        .map(|r| r.engine)
        .or_else(|| {
            reviewer_id
                .as_deref()
                .and_then(|bid| core.store.get_bot(bid).ok().flatten())
                .map(|b| b.engine)
        })
        .unwrap_or(EngineKind::ClaudeCode);

    let round = task.review_rounds + 1;
    let report = ReviewReport {
        round,
        reviewer_run_id,
        reviewer_engine,
        is_final_audit: task.lane == RiskLane::Full || is_race,
        winner_candidate: winner_candidate.clone(),
        approved: effective_approved,
        summary: summary.clone(),
        findings,
        created_at: core.now_utc_ts(),
    };
    task.review_rounds = round;
    task.review_reports.push(report);

    if effective_approved {
        if is_race && task.winner_run_id.is_none() {
            let winner_label = winner_candidate.as_deref().unwrap_or("a");
            finalize_race_winner(core, &mut task, winner_label).await?;
        }
        promote_task_to_done(core, &mut task).await?;
    } else if is_race && round < REVIEW_REWORK_HARD_CAP && (winner_candidate.is_some() || task.winner_run_id.is_some()) {
        if task.winner_run_id.is_none()
            && let Some(winner_label) = winner_candidate.as_deref()
        {
            finalize_race_winner(core, &mut task, winner_label).await?;
        }
        task.status = TaskStatus::Rework;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    } else if is_race {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Blocker,
            json!({
                "kind": "race_rejected",
                "task_id": task.id,
                "round": round,
                "summary": summary,
            }),
        )
        .await;
    } else if round < REVIEW_REWORK_HARD_CAP {
        task.status = TaskStatus::Rework;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    } else {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Blocker,
            json!({
                "kind": "review_rework_exhausted",
                "task_id": task.id,
                "round": round,
                "summary": summary,
            }),
        )
        .await;
    }

    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    core.notify_scheduler();
    Ok(task)
}

pub(crate) async fn adjudicate_finding(
    core: &Arc<DaemonCore>,
    task_id: &str,
    round: u32,
    finding_index: usize,
    adjudication: FindingAdjudication,
    note: Option<String>,
) -> Result<BlackboardTask, (String, String)> {
    let mut task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;

    let report = task
        .review_reports
        .iter_mut()
        .find(|r| r.round == round)
        .ok_or_else(|| ("not_found".into(), format!("review round {round} not found")))?;
    let finding = report.findings.get_mut(finding_index).ok_or_else(|| {
        (
            "not_found".into(),
            format!("finding index {finding_index} not found in round {round}"),
        )
    })?;
    finding.adjudication = Some(adjudication);
    finding.adjudication_note = note;

    let remaining = count_active_blockers(&report.findings);
    let is_latest = task
        .review_reports
        .last()
        .is_some_and(|r| r.round == round);
    let winner_label = task
        .review_reports
        .last()
        .and_then(|r| r.winner_candidate.clone());
    let is_race = task.execution_mode == TaskExecutionMode::Race;

    if is_latest
        && remaining == 0
        && matches!(task.status, TaskStatus::Rework | TaskStatus::Escalated)
        && (!is_race || winner_label.is_some() || task.winner_run_id.is_some())
    {
        if let Some(last) = task.review_reports.last_mut() {
            last.approved = true;
        }
        if is_race && task.winner_run_id.is_none()
            && let Some(label) = winner_label.as_deref()
        {
            finalize_race_winner(core, &mut task, label).await?;
        }
        promote_task_to_done(core, &mut task).await?;
    } else {
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    }

    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    core.notify_scheduler();
    Ok(task)
}

async fn finalize_race_winner(
    core: &Arc<DaemonCore>,
    task: &mut BlackboardTask,
    winner_label: &str,
) -> Result<(), (String, String)> {
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let runs = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .map_err(err_store)?;
    let (win_role, lose_role) = match winner_label {
        "a" | "A" => (WorkerRunRole::RaceCandidateA, WorkerRunRole::RaceCandidateB),
        "b" | "B" => (WorkerRunRole::RaceCandidateB, WorkerRunRole::RaceCandidateA),
        other => {
            return Err((
                "invalid_input".into(),
                format!("winner_candidate must be 'a' or 'b', got '{other}'"),
            ));
        }
    };
    let winner_run = runs
        .iter()
        .filter(|r| r.role == win_role)
        .max_by_key(|r| r.attempt)
        .ok_or_else(|| ("not_found".into(), format!("winner candidate '{winner_label}' run not found")))?;
    let loser_run = runs
        .iter()
        .filter(|r| r.role == lose_role)
        .max_by_key(|r| r.attempt);

    task.winner_run_id = Some(winner_run.id.clone());
    if winner_run.worktree_path != project.primary_repo_path && winner_run.worktree_path.exists() {
        auto_commit_worktree_changes(&winner_run.worktree_path, &task.id)?;
    }
    let final_branch = format!("swarmoo/{}", task.id);
    if let Some(win_branch) = winner_run.branch.as_deref() {
        let _ = run_git(
            Some(&project.primary_repo_path),
            &["branch", "-f", &final_branch, win_branch],
        );
        task.branch = Some(final_branch);
    }

    if let Some(loser) = loser_run {
        let _ = core
            .worktrees
            .teardown(&project.primary_repo_path, &loser.worktree_path, true);
        if let Some(loser_branch) = loser.branch.as_deref() {
            let _ = run_git(
                Some(&project.primary_repo_path),
                &["branch", "-D", loser_branch],
            );
        }
    }
    core.scheduler.pending_race_eval.lock().remove(&task.id);
    Ok(())
}

pub(crate) fn auto_commit_worktree_changes(wt_path: &Path, task_id: &str) -> Result<(), (String, String)> {
    let add_out = safe_git_command(Some(wt_path))
        .args(["add", "-A"])
        .output()
        .map_err(|e| ("git_error".into(), format!("git add failed in {}: {e}", wt_path.display())))?;
    if !add_out.status.success() {
        return Err((
            "git_error".into(),
            format!(
                "git add failed: {}",
                String::from_utf8_lossy(&add_out.stderr).trim()
            ),
        ));
    }
    let staged_clean = safe_git_command(Some(wt_path))
        .args(["diff", "--cached", "--quiet"])
        .status()
        .is_ok_and(|s| s.success());
    if !staged_clean {
        let msg = format!("swarmoo({task_id}): complete");
        let commit_out = safe_git_command(Some(wt_path))
            .args([
                "-c",
                "user.name=Swarmoo",
                "-c",
                "user.email=swarmoo@local",
                "commit",
                "-m",
                &msg,
            ])
            .output()
            .map_err(|e| ("git_error".into(), format!("git commit failed: {e}")))?;
        if !commit_out.status.success() {
            return Err((
                "git_error".into(),
                format!(
                    "git commit failed: {}",
                    String::from_utf8_lossy(&commit_out.stderr).trim()
                ),
            ));
        }
    }
    Ok(())
}

fn land_completed_task_worktree(
    core: &DaemonCore,
    project: &Project,
    task: &BlackboardTask,
) -> Result<(), (String, String)> {
    ensure_legacy_task(task)?;
    if !is_git_worktree_project(&project.primary_repo_path) {
        return Ok(());
    }
    let runs = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .unwrap_or_default();
    let target_run = if let Some(ref win_id) = task.winner_run_id {
        runs.iter().find(|r| &r.id == win_id)
    } else {
        runs.iter()
            .filter(|r| r.role == WorkerRunRole::Implementer)
            .max_by_key(|r| r.attempt)
    };
    let (wt_path, branch_hint) = if let Some(r) = target_run {
        (r.worktree_path.clone(), r.branch.clone())
    } else if let Some(bot) = task
        .assignee_bot_id
        .as_deref()
        .and_then(|bid| core.store.get_bot(bid).ok().flatten())
        && let Some(wt) = bot.worktree_path
    {
        (wt, task.branch.clone())
    } else {
        return Ok(());
    };

    if wt_path == project.primary_repo_path || !wt_path.exists() {
        return Ok(());
    }
    auto_commit_worktree_changes(&wt_path, &task.id)?;
    if let Some(ref final_branch) = task.branch
        && branch_hint.as_deref() != Some(final_branch.as_str())
    {
        let _ = run_git(Some(&wt_path), &["branch", "-f", final_branch, "HEAD"]);
    }

    let merge_ref = task
        .branch
        .clone()
        .or(branch_hint)
        .or_else(|| {
            safe_git_command(Some(&wt_path))
                .args(["rev-parse", "--verify", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        });
    if let Some(ref target_ref) = merge_ref {
        let already_merged = safe_git_command(Some(&project.primary_repo_path))
            .args(["merge-base", "--is-ancestor", target_ref, "HEAD"])
            .status()
            .is_ok_and(|s| s.success());
        if !already_merged {
            let merge_out = safe_git_command(Some(&project.primary_repo_path))
                .args([
                    "-c",
                    "user.name=Swarmoo",
                    "-c",
                    "user.email=swarmoo@local",
                    "merge",
                    "--no-edit",
                    target_ref,
                ])
                .output()
                .map_err(|e| ("merge_conflict".into(), format!("git merge failed: {e}")))?;
            if !merge_out.status.success() {
                let _ = safe_git_command(Some(&project.primary_repo_path))
                    .args(["merge", "--abort"])
                    .output();
                return Err((
                    "merge_conflict".into(),
                    format!(
                        "failed to merge '{target_ref}' into primary repo: {}",
                        String::from_utf8_lossy(&merge_out.stderr).trim()
                    ),
                ));
            }
        }
    }

    // Preserve resident Track-1 Bot worktrees; tear down ephemeral headless Worker worktrees.
    if task.assignee_bot_id.is_none() {
        let _ = core
            .worktrees
            .teardown(&project.primary_repo_path, &wt_path, true);
    }
    Ok(())
}

async fn promote_task_to_done(
    core: &Arc<DaemonCore>,
    task: &mut BlackboardTask,
) -> Result<(), (String, String)> {
    if let Ok(Some(project)) = core.store.get_project(&task.project_id)
        && let Err((code, msg)) = land_completed_task_worktree(core, &project, task)
    {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Blocker,
            json!({
                "kind": code,
                "task_id": task.id,
                "error": msg,
            }),
        )
        .await;
        return Ok(());
    }
    task.status = TaskStatus::Done;
    task.active_run_ids.clear();
    core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    release_task_lease(core, &task.id).await;
    cascade_unlock_dependents(core, &task.project_id, &task.id).await;
    Ok(())
}

async fn cascade_unlock_dependents(core: &Arc<DaemonCore>, project_id: &str, done_task_id: &str) {
    let Ok(tasks) = core.store.list_tasks(Some(project_id)) else {
        return;
    };
    let done_ids: HashSet<String> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| t.id.clone())
        .collect();
    for mut cand in tasks {
        if cand.status == TaskStatus::Blocked
            && cand.deps.iter().any(|d| d == done_task_id)
            && cand.deps.iter().all(|d| done_ids.contains(d))
        {
            cand.status = TaskStatus::Pending;
            if core.store.upsert_task(cand.clone()).await.is_ok() {
                core.emit_event(IpcEvent::TaskUpdated(cand));
                core.notify_scheduler();
            }
        }
    }
}

async fn release_task_lease(core: &Arc<DaemonCore>, task_id: &str) {
    core.scheduler.leases.lock().release_for_task(task_id);
    let _ = core.store.release_scope_lease(task_id).await;
}

fn count_active_blockers(findings: &[ReviewFinding]) -> usize {
    findings
        .iter()
        .filter(|f| {
            f.severity == ReviewSeverity::Blocker && f.adjudication != Some(FindingAdjudication::Drop)
        })
        .count()
}

pub(crate) fn load_ratchet_trust_map(core: &DaemonCore) -> SkillScriptTrustMap {
    let mut map = SkillScriptTrustMap::new();
    if let Ok(records) = core.store.list_skill_script_trust() {
        for rec in records {
            map.insert(
                (rec.skill_id, rec.layer),
                SkillScriptTrustEntry {
                    trusted: rec.trusted,
                    scripts_tree_sha256: rec.scripts_tree_sha256,
                },
            );
        }
    }
    map
}

pub(crate) fn resolve_or_load_bundle(
    core: &DaemonCore,
    project: &Project,
    task: &BlackboardTask,
    worker_role: WorkerRunRole,
    explicit_role: BotRole,
) -> Result<ResolvedCapabilityBundle, (String, String)> {
    let bindings = core
        .store
        .list_capability_bindings(Some(&project.id))
        .map_err(err_store)?;
    let req = ResolveBundleRequest {
        project_id: &project.id,
        project_repo: Some(&project.primary_repo_path),
        bindings: &bindings,
        role: explicit_role,
        worker_role: Some(worker_role),
        bot_id: task.assignee_bot_id.as_deref(),
        task: Some(task),
        explicit_model_slot: None,
    };
    core.capabilities
        .resolve_bundle(&req)
        .map_err(err_capability)
}

fn err_capability(e: CapabilityError) -> (String, String) {
    ("capability_error".into(), e.to_string())
}

fn merge_ratchet_results(task: &mut BlackboardTask, results: Vec<RatchetResult>) {
    let mut pow = task
        .pow_evidence_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<PowEvidence>(raw).ok())
        .unwrap_or(PowEvidence {
            commands: Vec::new(),
            diff_stat: String::new(),
            notes: None,
            ratchets: Vec::new(),
        });
    pow.ratchets.extend(results);
    task.pow_evidence_json = serde_json::to_string(&pow).ok();
}

struct RatchetSingleFlight<'a> {
    set: &'a Mutex<HashSet<String>>,
    task_id: String,
}

impl Drop for RatchetSingleFlight<'_> {
    fn drop(&mut self) {
        self.set.lock().remove(&self.task_id);
    }
}

fn apply_effective_lane(
    core: &DaemonCore,
    project: &Project,
    task: &mut BlackboardTask,
    bundle: &ResolvedCapabilityBundle,
) -> Result<(), (String, String)> {
    let elevated = task.lane.max(bundle.effective_lane);
    if elevated == RiskLane::Full && task.lane != RiskLane::Full {
        let ns = swarmoo_store::project_namespace(&project.id);
        let has_spec = task
            .spec_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .is_some_and(|k| core.store.get_blackboard(&ns, k).ok().flatten().is_some());
        if !has_spec {
            return Err((
                "spec_required_for_full_lane".into(),
                format!(
                    "scenario elevated task '{}' to RiskLane::Full without a valid spec_key",
                    task.id
                ),
            ));
        }
    }
    task.lane = elevated;
    Ok(())
}

pub(crate) async fn run_ratchets_for_task(
    core: &Arc<DaemonCore>,
    task_id: &str,
) -> Result<Vec<RatchetResult>, (String, String)> {
    if !core
        .scheduler
        .ratcheting_tasks
        .lock()
        .insert(task_id.to_string())
    {
        return Ok(Vec::new());
    }
    let _single_flight = RatchetSingleFlight {
        set: &core.scheduler.ratcheting_tasks,
        task_id: task_id.to_string(),
    };
    let mut task = core
        .store
        .get_task(task_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
    ensure_legacy_task(&task)?;
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;

    let bundle = match task.resolved_bundle_hash.as_deref() {
        Some(hash) => core
            .capabilities
            .load_bundle(hash)
            .map_err(err_capability)?,
        None => {
            let b = resolve_or_load_bundle(
                core,
                &project,
                &task,
                WorkerRunRole::Implementer,
                BotRole::Worker,
            )?;
            task.resolved_bundle_hash = Some(b.bundle_hash.clone());
            b
        }
    };
    if let Err((code, msg)) = apply_effective_lane(core, &project, &mut task, &bundle) {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Blocker,
            json!({ "kind": code, "task_id": task.id, "error": msg }),
        )
        .await;
        core.emit_event(IpcEvent::TaskUpdated(task));
        return Err((code, msg));
    }

    let last_run = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .map_err(err_store)?
        .into_iter()
        .filter(|r| matches!(r.role, WorkerRunRole::Implementer))
        .max_by_key(|r| r.attempt);

    let wt_path = last_run
        .as_ref()
        .map(|r| r.worktree_path.clone())
        .or_else(|| {
            task.assignee_bot_id
                .as_deref()
                .and_then(|bid| core.store.get_bot(bid).ok().flatten())
                .and_then(|b| b.worktree_path)
        })
        .unwrap_or_else(|| project.primary_repo_path.clone());

    let pre_snapshot = last_run
        .as_ref()
        .and_then(|r| core.scheduler.pre_snapshots.lock().remove(&r.id));
    let trust_map = load_ratchet_trust_map(core);
    let outcome = core
        .ratchet_executor
        .execute_bundle_ratchets(
            &bundle,
            &wt_path,
            &project.primary_repo_path,
            &task.write_allowlist,
            pre_snapshot.as_ref(),
            &trust_map,
        )
        .await;

    if core.scheduler.user_cancelled_tasks.lock().contains(task_id)
        || core.store.get_task(task_id).ok().flatten().is_none()
    {
        return Ok(outcome.results);
    }

    let results = outcome.results.clone();
    merge_ratchet_results(&mut task, outcome.results.clone());

    if let Some(skill_id) = outcome.untrusted_skill_id {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Approval,
            json!({
                "kind": "untrusted_skill_script",
                "task_id": task.id,
                "skill_id": skill_id,
            }),
        )
        .await;
    } else if !outcome.passed {
        task.ratchet_attempts = task.ratchet_attempts.saturating_add(1);
        if !outcome.protected_swarmoo_violation
            && task.execution_mode == TaskExecutionMode::Single
            && task.ratchet_attempts < RATCHET_REPAIR_HARD_CAP
            && task.assignee_bot_id.is_none()
            && last_run.as_ref().is_some_and(|r| r.cli_session_id.is_some())
        {
            let summary = format_ratchet_failure_prompt(&task.id, &results);
            task.status = TaskStatus::InProgress;
            task.active_run_ids.clear();
            core.store.upsert_task(task.clone()).await.map_err(err_store)?;
            core.scheduler
                .pending_repair_prompts
                .lock()
                .insert(task.id.clone(), summary);
        } else {
            task.status = TaskStatus::Escalated;
            task.active_run_ids.clear();
            core.store.upsert_task(task.clone()).await.map_err(err_store)?;
            release_task_lease(core, &task.id).await;
            post_user_inbox(
                core,
                &task.project_id,
                InboxCategory::Blocker,
                json!({
                    "kind": if outcome.protected_swarmoo_violation {
                        "protected_swarmoo_dir"
                    } else {
                        "ratchet_failed"
                    },
                    "task_id": task.id,
                    "ratchet_attempts": task.ratchet_attempts,
                    "results": results,
                }),
            )
            .await;
        }
    } else if task.lane == RiskLane::Fast {
        promote_task_to_done(core, &mut task).await?;
    } else {
        task.status = TaskStatus::ReadyForReview;
        task.active_run_ids.clear();
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    }

    core.emit_event(IpcEvent::TaskUpdated(task));
    core.notify_scheduler();
    Ok(results)
}

fn format_ratchet_failure_prompt(task_id: &str, results: &[RatchetResult]) -> String {
    let mut lines = vec![format!(
        "Daemon Ratchets failed for task {task_id}. Fix the issues below and finish cleanly (this is your single automatic repair attempt):"
    )];
    for r in results {
        if r.exit_code != 0 || r.timed_out {
            lines.push(format!(
                "- [{}] `{}` exit={} timed_out={}: {}",
                r.ratchet_id, r.command, r.exit_code, r.timed_out, r.summary
            ));
        }
    }
    lines.join("\n")
}

fn format_rework_prompt(task: &BlackboardTask) -> String {
    let mut lines = vec![format!(
        "Review requested rework on task {} ('{}'). Fix every accepted BLOCKER below:",
        task.id, task.title
    )];
    if let Some(last) = task.review_reports.last() {
        for (idx, f) in last.findings.iter().enumerate() {
            if f.severity == ReviewSeverity::Blocker
                && f.adjudication != Some(FindingAdjudication::Drop)
            {
                lines.push(format!(
                    "- BLOCKER #{idx} ({}:{}): {}",
                    f.file.as_deref().unwrap_or("?"),
                    f.line.unwrap_or(0),
                    f.rationale
                ));
            }
        }
    }
    lines.join("\n")
}

pub(crate) async fn post_user_inbox(
    core: &Arc<DaemonCore>,
    project_id: &str,
    category: InboxCategory,
    payload: Value,
) {
    let item = InboxItem {
        id: format!("inb-{}", Uuid::new_v4().simple()),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some(project_id.to_string()),
        category,
        status: InboxStatus::Pending,
        payload_json: payload.to_string(),
        pow_evidence_json: None,
        priority: PRIORITY_HUMAN,
        created_at: core.now_utc_ts(),
    };
    if core.store.insert_inbox_item(item.clone()).await.is_ok() {
        core.emit_event(IpcEvent::InboxUpdated {
            item_id: item.id,
            scope: "user".into(),
        });
    }
}

pub(crate) async fn on_inbox_resolved(core: &Arc<DaemonCore>, item: &InboxItem, approved: bool) {
    if !approved {
        return;
    }
    let Ok(payload) = serde_json::from_str::<Value>(&item.payload_json) else {
        return;
    };
    if payload.get("kind").and_then(Value::as_str) == Some("single_engine_race_confirm")
        && let Some(task_id) = payload.get("task_id").and_then(Value::as_str)
        && let Ok(Some(mut task)) = core.store.get_task(task_id)
        && task.orchestration_run_id.is_none()
        && task.status == TaskStatus::Blocked
    {
        task.execution_mode = TaskExecutionMode::Single;
        task.status = TaskStatus::Pending;
        if core.store.upsert_task(task.clone()).await.is_ok() {
            core.emit_event(IpcEvent::TaskUpdated(task));
            core.notify_scheduler();
        }
    }
}

pub(crate) async fn dispatch_ready(core: &Arc<DaemonCore>, now: i64) {
    let Ok(_guard) = core.scheduler.dispatch_lock.try_lock() else {
        return;
    };

    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    let max_workers = core.config.lock().scheduler.max_concurrent_workers.max(1);

    let Ok(tasks) = core.store.list_tasks(None) else {
        return;
    };
    let tasks: Vec<BlackboardTask> = tasks
        .into_iter()
        .filter(|t| t.orchestration_run_id.is_none())
        .collect();

    // 1. Run pending Ratcheting tasks (e.g., from Track-1 resident PTY Bots).
    for task in tasks.iter().filter(|t| t.status == TaskStatus::Ratcheting) {
        if task.execution_mode == TaskExecutionMode::Single {
            let _ = run_ratchets_for_task(core, &task.id).await;
        }
    }

    // Reload after any inline ratchet transitions.
    let Ok(tasks) = core.store.list_tasks(None) else {
        return;
    };
    let tasks: Vec<BlackboardTask> = tasks
        .into_iter()
        .filter(|t| t.orchestration_run_id.is_none())
        .collect();

    // 2. Spawn 1x Ratchet repairs queued on InProgress tasks.
    let repairs: Vec<(String, String)> = {
        let mut g = core.scheduler.pending_repair_prompts.lock();
        g.drain().collect()
    };
    for (task_id, repair_prompt) in repairs {
        if let Ok(Some(task)) = core.store.get_task(&task_id)
            && task.orchestration_run_id.is_none()
            && task.status == TaskStatus::InProgress
            && let Err((_, msg)) = spawn_resumed_implementer(core, &task, repair_prompt, now).await
        {
            escalate_spawn_failure(core, &task, "ratchet_repair_spawn_failed", &msg).await;
        }
    }

    // 3. Rework tasks: resume Implementer with accepted Blocker findings.
    for task in tasks.iter().filter(|t| {
        t.status == TaskStatus::Rework
            && t.assignee_bot_id.is_none()
            && t.active_run_ids.is_empty()
    }) {
        if core.scheduler.active_run_count() >= max_workers {
            break;
        }
        let prompt = format_rework_prompt(task);
        if let Err((_, msg)) = spawn_resumed_implementer(core, task, prompt, now).await {
            escalate_spawn_failure(core, task, "rework_spawn_failed", &msg).await;
        }
    }

    // 4. ReadyForReview tasks: spawn heterogeneous read-only SpecialistReviewer.
    for task in tasks.iter().filter(|t| {
        t.status == TaskStatus::ReadyForReview
            && t.assignee_bot_id.is_none()
            && t.active_run_ids.is_empty()
    }) {
        if core.scheduler.active_run_count() >= max_workers {
            break;
        }
        if !candidates.is_empty()
            && let Err((_, msg)) = spawn_specialist_reviewer(core, task, &candidates, now).await
        {
            escalate_spawn_failure(core, task, "reviewer_spawn_failed", &msg).await;
        }
    }

    // 5. RaceJudging tasks: spawn read-only FinalReviewer with extra_read_dirs.
    for task in tasks.iter().filter(|t| {
        t.status == TaskStatus::RaceJudging
            && !has_active_role_run(core, &t.id, WorkerRunRole::FinalReviewer)
    }) {
        if core.scheduler.active_run_count() >= max_workers {
            break;
        }
        if !candidates.is_empty()
            && let Err((_, msg)) = spawn_final_reviewer(core, task, &candidates, now).await
        {
            escalate_spawn_failure(core, task, "final_reviewer_spawn_failed", &msg).await;
        }
    }

    // 6. Pending headless tasks (Lane A/B/C Single or Race).
    let mut pending: Vec<BlackboardTask> = tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::Pending && t.assignee_bot_id.is_none())
        .collect();
    pending.sort_by(|a, b| a.id.cmp(&b.id));

    for task in pending {
        if core.scheduler.active_run_count() >= max_workers {
            break;
        }
        if candidates.is_empty() {
            break;
        }
        let _ = dispatch_pending_task(core, task, &candidates, now).await;
    }
}

fn has_active_role_run(core: &Arc<DaemonCore>, task_id: &str, role: WorkerRunRole) -> bool {
    let cancels = core.scheduler.active_cancels.lock();
    core.store
        .list_worker_runs(None, Some(task_id), None, None)
        .unwrap_or_default()
        .into_iter()
        .any(|r| r.role == role && cancels.contains_key(&r.id))
}

async fn escalate_spawn_failure(
    core: &Arc<DaemonCore>,
    task: &BlackboardTask,
    kind: &str,
    msg: &str,
) {
    let mut updated = task.clone();
    updated.status = TaskStatus::Escalated;
    updated.active_run_ids.clear();
    let _ = core.store.upsert_task(updated.clone()).await;
    release_task_lease(core, &task.id).await;
    post_user_inbox(
        core,
        &task.project_id,
        InboxCategory::Blocker,
        json!({ "kind": kind, "task_id": task.id, "error": msg }),
    )
    .await;
    core.emit_event(IpcEvent::TaskUpdated(updated));
}

async fn dispatch_pending_task(
    core: &Arc<DaemonCore>,
    mut task: BlackboardTask,
    candidates: &[EngineKind],
    now: i64,
) -> Result<(), (String, String)> {
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let tiering = core.effective_project_tiering(&project);

    if task.execution_mode == TaskExecutionMode::Race {
        let (eng_a, eng_b) = match EngineRouter::select_race_engines(candidates, &task.race_engines) {
            Ok(pair) => pair,
            Err(RaceRouteError::NeedConfirmSingleEngine(only)) => {
                task.status = TaskStatus::Blocked;
                core.store.upsert_task(task.clone()).await.map_err(err_store)?;
                post_user_inbox(
                    core,
                    &task.project_id,
                    InboxCategory::Decision,
                    json!({
                        "kind": "single_engine_race_confirm",
                        "task_id": task.id,
                        "available_engine": engine_slug(only),
                        "message": "Only one headless CLI engine is available. Approve to degrade Race to Full Single."
                    }),
                )
                .await;
                core.emit_event(IpcEvent::TaskUpdated(task));
                return Ok(());
            }
            Err(RaceRouteError::NoEnginesAvailable) => return Ok(()),
        };

        let run_a_id = format!("run-{}", Uuid::new_v4().simple());
        let run_b_id = format!("run-{}", Uuid::new_v4().simple());
        let lease = match core.scheduler.leases.lock().try_acquire(
            &task.project_id,
            &task.id,
            &run_a_id,
            &task.scope,
            &task.write_allowlist,
            now,
        ) {
            Ok(l) => l,
            Err(_) => return Ok(()),
        };
        if let Err(err) = core.store.acquire_scope_lease(lease).await {
            core.scheduler.leases.lock().release_for_task(&task.id);
            return Err(err_store(err));
        }

        let bundle = match resolve_or_load_bundle(
            core,
            &project,
            &task,
            WorkerRunRole::RaceCandidateA,
            BotRole::Worker,
        ) {
            Ok(b) => b,
            Err((code, msg)) => {
                escalate_spawn_failure(core, &task, &code, &msg).await;
                return Err((code, msg));
            }
        };
        if let Err((code, msg)) = apply_effective_lane(core, &project, &mut task, &bundle) {
            escalate_spawn_failure(core, &task, &code, &msg).await;
            return Err((code, msg));
        }
        let (wt_a, br_a) = match allocate_task_worktree(core, &project, &format!("{}-race-a", task.id)) {
            Ok(v) => v,
            Err(e) => {
                release_task_lease(core, &task.id).await;
                return Err(e);
            }
        };
        let (wt_b, br_b) = match allocate_task_worktree(core, &project, &format!("{}-race-b", task.id)) {
            Ok(v) => v,
            Err(e) => {
                let _ = core.worktrees.teardown(&project.primary_repo_path, &wt_a, true);
                release_task_lease(core, &task.id).await;
                return Err(e);
            }
        };

        let (model_a, effort_a) = resolve_model_and_effort(&tiering, ModelSlot::Coder, eng_a);
        let (model_b, effort_b) = resolve_model_and_effort(&tiering, ModelSlot::Coder, eng_b);
        task.resolved_bundle_hash = Some(bundle.bundle_hash.clone());
        task.status = TaskStatus::InProgress;
        task.active_run_ids = vec![run_a_id.clone(), run_b_id.clone()];
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        core.emit_event(IpcEvent::TaskUpdated(task.clone()));

        let prompt = format_implementer_prompt(&task, None);
        if let Err((code, msg)) = spawn_worker_run(
            core,
            &project,
            &task,
            &bundle,
            SpawnRunParams {
                run_id: run_a_id.clone(),
                parent_run_id: None,
                attempt: 1,
                role: WorkerRunRole::RaceCandidateA,
                engine: eng_a,
                model: model_a,
                effort: effort_a,
                worktree_path: wt_a.clone(),
                branch: Some(br_a),
                extra_read_dirs: Vec::new(),
                resume_session_id: None,
                fallback_warning: None,
                prompt: prompt.clone(),
                now,
            },
        )
        .await
        {
            let _ = core.worktrees.teardown(&project.primary_repo_path, &wt_a, true);
            let _ = core.worktrees.teardown(&project.primary_repo_path, &wt_b, true);
            escalate_spawn_failure(core, &task, "worker_spawn_failed", &msg).await;
            return Err((code, msg));
        }
        if let Err((code, msg)) = spawn_worker_run(
            core,
            &project,
            &task,
            &bundle,
            SpawnRunParams {
                run_id: run_b_id,
                parent_run_id: None,
                attempt: 1,
                role: WorkerRunRole::RaceCandidateB,
                engine: eng_b,
                model: model_b,
                effort: effort_b,
                worktree_path: wt_b.clone(),
                branch: Some(br_b),
                extra_read_dirs: Vec::new(),
                resume_session_id: None,
                fallback_warning: None,
                prompt,
                now,
            },
        )
        .await
        {
            if let Some(cancel_tx) = core.scheduler.active_cancels.lock().remove(&run_a_id) {
                let _ = cancel_tx.send(true);
            }
            let _ = core.worktrees.teardown(&project.primary_repo_path, &wt_a, true);
            let _ = core.worktrees.teardown(&project.primary_repo_path, &wt_b, true);
            escalate_spawn_failure(core, &task, "worker_spawn_failed", &msg).await;
            return Err((code, msg));
        }
        return Ok(());
    }

    let Some((engine, model, effort)) = EngineRouter::select_implementer(candidates, &tiering)
    else {
        return Ok(());
    };
    let run_id = format!("run-{}", Uuid::new_v4().simple());
    let lease = match core.scheduler.leases.lock().try_acquire(
        &task.project_id,
        &task.id,
        &run_id,
        &task.scope,
        &task.write_allowlist,
        now,
    ) {
        Ok(l) => l,
        Err(_) => return Ok(()),
    };
    if let Err(err) = core.store.acquire_scope_lease(lease).await {
        core.scheduler.leases.lock().release_for_task(&task.id);
        return Err(err_store(err));
    }

    let bundle = match resolve_or_load_bundle(
        core,
        &project,
        &task,
        WorkerRunRole::Implementer,
        BotRole::Worker,
    ) {
        Ok(b) => b,
        Err((code, msg)) => {
            escalate_spawn_failure(core, &task, &code, &msg).await;
            return Err((code, msg));
        }
    };
    if let Err((code, msg)) = apply_effective_lane(core, &project, &mut task, &bundle) {
        escalate_spawn_failure(core, &task, &code, &msg).await;
        return Err((code, msg));
    }

    let (worktree_path, branch) = if is_git_worktree_project(&project.primary_repo_path) {
        match allocate_task_worktree(core, &project, &task.id) {
            Ok((wt, br)) => (wt, Some(br)),
            Err(e) => {
                release_task_lease(core, &task.id).await;
                return Err(e);
            }
        }
    } else {
        if let Ok(snap) = FileSnapshot::capture(&project.primary_repo_path) {
            core.scheduler.pre_snapshots.lock().insert(run_id.clone(), snap);
        }
        (project.primary_repo_path.clone(), None)
    };

    task.resolved_bundle_hash = Some(bundle.bundle_hash.clone());
    task.branch = branch.clone().or(task.branch);
    task.status = TaskStatus::InProgress;
    task.active_run_ids = vec![run_id.clone()];
    core.store.upsert_task(task.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));

    let prompt = format_implementer_prompt(&task, None);
    let wt_for_cleanup = worktree_path.clone();
    if let Err((code, msg)) = spawn_worker_run(
        core,
        &project,
        &task,
        &bundle,
        SpawnRunParams {
            run_id,
            parent_run_id: None,
            attempt: 1,
            role: WorkerRunRole::Implementer,
            engine,
            model,
            effort,
            worktree_path,
            branch,
            extra_read_dirs: Vec::new(),
            resume_session_id: None,
            fallback_warning: None,
            prompt,
            now,
        },
    )
    .await
    {
        if wt_for_cleanup != project.primary_repo_path {
            let _ = core
                .worktrees
                .teardown(&project.primary_repo_path, &wt_for_cleanup, true);
        }
        escalate_spawn_failure(core, &task, "worker_spawn_failed", &msg).await;
        return Err((code, msg));
    }
    Ok(())
}

fn allocate_task_worktree(
    core: &DaemonCore,
    project: &Project,
    slug: &str,
) -> Result<(PathBuf, String), (String, String)> {
    let wt = core
        .worktrees
        .create(&WorktreeCreateOptions {
            project_id: project.id.clone(),
            slug: slug.to_string(),
            primary_repo: project.primary_repo_path.clone(),
            branch: Some(format!("swarmoo/{slug}")),
            base_ref: "HEAD".into(),
        })
        .map_err(|e| ("worktree_error".into(), e.to_string()))?;
    if let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&project.primary_repo_path) {
        let _ = bootstrap_workspace(&project.primary_repo_path, &wt.path, &ws_cfg);
    }
    Ok((wt.path, wt.branch))
}

async fn spawn_resumed_implementer(
    core: &Arc<DaemonCore>,
    task: &BlackboardTask,
    prompt: String,
    now: i64,
) -> Result<(), (String, String)> {
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let runs = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .map_err(err_store)?;
    let prev = runs
        .iter()
        .filter(|r| r.role == WorkerRunRole::Implementer)
        .max_by_key(|r| r.attempt)
        .or_else(|| {
            task.winner_run_id
                .as_deref()
                .and_then(|wid| runs.iter().find(|r| r.id == wid))
        })
        .cloned()
        .ok_or_else(|| ("not_found".into(), "previous implementer run not found".into()))?;
    let bundle = match task.resolved_bundle_hash.as_deref() {
        Some(h) => core.capabilities.load_bundle(h).map_err(err_capability)?,
        None => resolve_or_load_bundle(
            core,
            &project,
            task,
            WorkerRunRole::Implementer,
            BotRole::Worker,
        )?,
    };

    let run_id = format!("run-{}", Uuid::new_v4().simple());
    if !is_git_worktree_project(&project.primary_repo_path)
        && let Ok(snap) = FileSnapshot::capture(&project.primary_repo_path)
    {
        core.scheduler.pre_snapshots.lock().insert(run_id.clone(), snap);
    }

    let mut updated = task.clone();
    updated.status = TaskStatus::InProgress;
    updated.active_run_ids = vec![run_id.clone()];
    core.store.upsert_task(updated.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(updated.clone()));

    spawn_worker_run(
        core,
        &project,
        &updated,
        &bundle,
        SpawnRunParams {
            run_id,
            parent_run_id: Some(prev.id),
            attempt: prev.attempt + 1,
            role: WorkerRunRole::Implementer,
            engine: prev.engine,
            model: prev.model,
            effort: prev.effort,
            worktree_path: prev.worktree_path,
            branch: prev.branch,
            extra_read_dirs: Vec::new(),
            resume_session_id: prev.cli_session_id,
            fallback_warning: None,
            prompt,
            now,
        },
    )
    .await
}

async fn spawn_specialist_reviewer(
    core: &Arc<DaemonCore>,
    task: &BlackboardTask,
    candidates: &[EngineKind],
    now: i64,
) -> Result<(), (String, String)> {
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let prev_impl = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .map_err(err_store)?
        .into_iter()
        .filter(|r| r.role == WorkerRunRole::Implementer)
        .max_by_key(|r| r.attempt);
    let impl_engine = prev_impl
        .as_ref()
        .map(|r| r.engine)
        .unwrap_or(EngineKind::ClaudeCode);
    let wt_path = prev_impl
        .as_ref()
        .map(|r| r.worktree_path.clone())
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let branch = prev_impl.as_ref().and_then(|r| r.branch.clone());

    let tiering = core.effective_project_tiering(&project);
    let (engine, model, effort, warning) =
        EngineRouter::select_reviewer(candidates, impl_engine, &tiering)
            .ok_or_else(|| ("no_engine".into(), "no reviewer engine available".into()))?;
    if let Some(ref w) = warning {
        core.emit_event(IpcEvent::SchedulerNotice {
            project_id: task.project_id.clone(),
            task_id: Some(task.id.clone()),
            code: "single_engine_host".into(),
            message: w.clone(),
        });
    }

    let review_role = if task.lane == RiskLane::Full {
        WorkerRunRole::FinalReviewer
    } else {
        WorkerRunRole::SpecialistReviewer
    };
    let bundle = resolve_or_load_bundle(
        core,
        &project,
        task,
        review_role,
        BotRole::Reviewer,
    )?;
    let run_id = format!("run-{}", Uuid::new_v4().simple());
    let mut updated = task.clone();
    updated.status = TaskStatus::Reviewing;
    updated.active_run_ids = vec![run_id.clone()];
    core.store.upsert_task(updated.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(updated.clone()));

    let prompt = format_reviewer_prompt(&updated, false, &[]);
    spawn_worker_run(
        core,
        &project,
        &updated,
        &bundle,
        SpawnRunParams {
            run_id,
            parent_run_id: None,
            attempt: 1,
            role: review_role,
            engine,
            model,
            effort,
            worktree_path: wt_path,
            branch,
            extra_read_dirs: Vec::new(),
            resume_session_id: None,
            fallback_warning: warning,
            prompt,
            now,
        },
    )
    .await
}

async fn spawn_final_reviewer(
    core: &Arc<DaemonCore>,
    task: &BlackboardTask,
    candidates: &[EngineKind],
    now: i64,
) -> Result<(), (String, String)> {
    let project = core
        .store
        .get_project(&task.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let runs = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .map_err(err_store)?;
    let cand_a = runs
        .iter()
        .filter(|r| r.role == WorkerRunRole::RaceCandidateA)
        .max_by_key(|r| r.attempt);
    let cand_b = runs
        .iter()
        .filter(|r| r.role == WorkerRunRole::RaceCandidateB)
        .max_by_key(|r| r.attempt);
    let eng_a = cand_a.map(|r| r.engine).unwrap_or(EngineKind::ClaudeCode);
    let eng_b = cand_b.map(|r| r.engine).unwrap_or(EngineKind::Codex);
    let tiering = core.effective_project_tiering(&project);
    let (engine, model, effort, warning) =
        EngineRouter::select_final_reviewer(candidates, eng_a, eng_b, &tiering)
            .ok_or_else(|| ("no_engine".into(), "no final reviewer engine available".into()))?;

    let mut dirs = Vec::new();
    let mut labels = Vec::new();
    for (label, opt) in [("a", cand_a), ("b", cand_b)] {
        if let Some(run) = opt
            && task.active_run_ids.iter().any(|id| id == &run.id)
        {
            dirs.push(run.worktree_path.clone());
            labels.push(format!(
                "candidate '{label}': run_id={} engine={:?} branch={} worktree={}",
                run.id,
                run.engine,
                run.branch.as_deref().unwrap_or("-"),
                run.worktree_path.display()
            ));
        }
    }
    let cwd = dirs
        .first()
        .cloned()
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let extra_read_dirs = if dirs.len() > 1 {
        dirs[1..].to_vec()
    } else {
        Vec::new()
    };

    let bundle = resolve_or_load_bundle(
        core,
        &project,
        task,
        WorkerRunRole::FinalReviewer,
        BotRole::Reviewer,
    )?;
    let run_id = format!("run-{}", Uuid::new_v4().simple());
    let mut updated = task.clone();
    if !updated.active_run_ids.contains(&run_id) {
        updated.active_run_ids.push(run_id.clone());
    }
    core.store.upsert_task(updated.clone()).await.map_err(err_store)?;
    core.emit_event(IpcEvent::TaskUpdated(updated.clone()));

    let prompt = format_reviewer_prompt(&updated, true, &labels);
    spawn_worker_run(
        core,
        &project,
        &updated,
        &bundle,
        SpawnRunParams {
            run_id,
            parent_run_id: None,
            attempt: 1,
            role: WorkerRunRole::FinalReviewer,
            engine,
            model,
            effort,
            worktree_path: cwd,
            branch: None,
            extra_read_dirs,
            resume_session_id: None,
            fallback_warning: warning,
            prompt,
            now,
        },
    )
    .await
}

fn format_implementer_prompt(task: &BlackboardTask, delta: Option<&str>) -> String {
    let mut parts = vec![format!("Task {}: {}", task.id, task.title)];
    if !task.description.trim().is_empty() {
        parts.push(task.description.clone());
    }
    if let Some(spec_key) = task.spec_key.as_deref() {
        parts.push(format!(
            "Spec key: project:{}/{} (read via bb_get before implementing).",
            task.project_id, spec_key
        ));
    }
    if !task.write_allowlist.is_empty() {
        parts.push(format!(
            "Allowed write paths: {}",
            task.write_allowlist.join(", ")
        ));
    }
    if let Some(d) = delta {
        parts.push(d.to_string());
    }
    parts.join("\n\n")
}

fn format_reviewer_prompt(
    task: &BlackboardTask,
    is_race: bool,
    candidate_lines: &[String],
) -> String {
    let mut parts = vec![format!(
        "Read-only review for task {} ('{}').",
        task.id, task.title
    )];
    if is_race {
        parts.push(format!(
            "Race candidates:\n{}",
            candidate_lines.join("\n")
        ));
        parts.push(format!(
            "MUST call task_review(task_id, summary, winner_candidate: \"a\"|\"b\", findings) before exiting (or CLI: swarmoo task review --task {} --summary \"<text>\" --winner a|b [--approve | --reject --blocker \"<file>:<line>:<rationale>\"] [--nit \"<rationale>\"]).",
            task.id
        ));
    } else {
        parts.push(format!(
            "MUST call task_review(task_id, summary, findings) before exiting (or CLI: swarmoo task review --task {} --summary \"<text>\" [--approve | --reject --blocker \"<file>:<line>:<rationale>\"] [--nit \"<rationale>\"]). Every BLOCKER requires file, line >= 1, and rationale; NIT never blocks.",
            task.id
        ));
    }
    parts.join("\n\n")
}

struct SpawnRunParams {
    run_id: String,
    parent_run_id: Option<String>,
    attempt: u32,
    role: WorkerRunRole,
    engine: EngineKind,
    model: Option<String>,
    effort: Option<String>,
    worktree_path: PathBuf,
    branch: Option<String>,
    extra_read_dirs: Vec<PathBuf>,
    resume_session_id: Option<String>,
    fallback_warning: Option<String>,
    prompt: String,
    now: i64,
}

fn spawn_worker_run<'a>(
    core: &'a Arc<DaemonCore>,
    project: &'a Project,
    task: &'a BlackboardTask,
    bundle: &'a ResolvedCapabilityBundle,
    p: SpawnRunParams,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), (String, String)>> + Send + 'a>> {
    Box::pin(async move {
    let read_only = matches!(
        p.role,
        WorkerRunRole::SpecialistReviewer | WorkerRunRole::FinalReviewer
    ) || bundle.policy.read_only;

    let budget_tokens = core.config.lock().hot_token_budget.max(1);
    let hot_context_body = compile_hot_memory_from_store(
        &core.store,
        &project.id,
        bundle,
        vec![format!("Task {}: {}", task.id, task.title)],
        budget_tokens,
    )
    .unwrap_or_else(|_| bundle.prompt_body.clone());

    let profile_dir = core.paths.profile_dir(&p.run_id);
    let hot_context_path = profile_dir.join("hot_context.md");
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
    let shim_dir = if !read_only {
        let dir = core.paths.shim_dir(&p.run_id);
        let _ = generate_shims(&dir, &exe, &DEFAULT_SHIM_TOOLS);
        Some(dir)
    } else {
        None
    };

    let worker_token = core.worker_tokens.issue(WorkerTokenBinding {
        worker_run_id: p.run_id.clone(),
        role: p.role,
        read_only,
        run_id: task.orchestration_run_id.clone(),
        milestone_scope: task.milestone_id.clone(),
        audit_attempt: None,
        layer: None,
        clean_profile_dir: if p.resume_session_id.is_none() {
            Some(profile_dir.clone())
        } else {
            None
        },
    });

    let plan = build_worker_launch_plan(&WorkerLaunchSpec {
        paths: core.paths.clone(),
        run_id: p.run_id.clone(),
        task_id: task.id.clone(),
        project_id: project.id.clone(),
        engine: p.engine,
        role: p.role,
        safety_mode: project.safety_mode,
        read_only,
        bundle_hash: bundle.bundle_hash.clone(),
        swarmoo_exe: exe,
        real_path: augmented_user_path(),
        shim_dir,
        worktree_path: p.worktree_path.clone(),
        extra_read_dirs: p.extra_read_dirs.clone(),
        model: p.model.clone(),
        effort: p.effort.clone(),
        hot_context_path,
        hot_context_body,
        prompt: p.prompt.clone(),
        resume_session_id: p.resume_session_id.clone(),
        orchestration_run_id: task.orchestration_run_id.clone(),
        milestone_id: task.milestone_id.clone(),
        generation: None,
        handoff_id: None,
        worker_token: Some(worker_token.clone()),
    })
    .map_err(|e| {
        core.worker_tokens.revoke(&worker_token);
        ("adapter_error".into(), e.to_string())
    })?;

    let mut run = WorkerRunRecord {
        id: p.run_id.clone(),
        project_id: project.id.clone(),
        task_id: task.id.clone(),
        parent_run_id: p.parent_run_id,
        attempt: p.attempt,
        role: p.role,
        engine: p.engine,
        model: p.model,
        effort: p.effort,
        cli_session_id: p.resume_session_id.clone(),
        worktree_path: p.worktree_path.clone(),
        branch: p.branch.clone(),
        bundle_hash: bundle.bundle_hash.clone(),
        read_only,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: p.fallback_warning,
        error_summary: None,
        started_at: p.now,
        finished_at: None,
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    };

    core.store
        .upsert_worker_run(run.clone())
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::WorkerRunUpdated(run.clone()));

    let cancel_rx = core.scheduler.register_cancel(&p.run_id);

    let mut handle = match core.worker_backend.spawn(&p.run_id, p.engine, plan).await {
        Ok(h) => h,
        Err(err) => {
            core.worker_tokens.revoke(&worker_token);
            core.scheduler.active_cancels.lock().remove(&p.run_id);
            let msg = redact_secrets(&err.to_string());
            run.status = WorkerRunStatus::Failed;
            run.error_summary = Some(msg.clone());
            run.finished_at = Some(core.now_utc_ts());
            let _ = core.store.upsert_worker_run(run.clone()).await;
            core.emit_event(IpcEvent::WorkerRunUpdated(run));
            return Err(("worker_spawn_error".into(), msg));
        }
    };

    let core_task = Arc::clone(core);
    let was_resumed = p.resume_session_id.is_some();
    let orig_prompt = p.prompt;
    let extra_dirs = p.extra_read_dirs;
    tokio::spawn(async move {
        let start = Instant::now();
        let outcome = consume_worker_stream(&mut *handle, cancel_rx, None, |ev| {
            let core_ev = Arc::clone(&core_task);
            let run_id_ev = run.id.clone();
            let task_id_ev = run.task_id.clone();
            let maybe_session_update = match &ev {
                WorkerStreamEvent::SessionStarted { cli_session_id } => {
                    run.cli_session_id = Some(cli_session_id.clone());
                    Some(run.clone())
                }
                _ => None,
            };
            async move {
                let out_ev = {
                    let mut g = core_ev.scheduler.projectors.lock();
                    let proj = g.ensure(&run_id_ev, &task_id_ev);
                    proj.project_event(&ev)
                };
                core_ev.emit_event(out_ev);
                if let Some(updated_run) = maybe_session_update {
                    let _ = core_ev.store.upsert_worker_run(updated_run.clone()).await;
                    core_ev.emit_event(IpcEvent::WorkerRunUpdated(updated_run));
                }
            }
        })
        .await;

        core_task.worker_tokens.revoke(&worker_token);
        core_task.scheduler.active_cancels.lock().remove(&run.id);

        if let Some(sid) = outcome.cli_session_id {
            run.cli_session_id = Some(sid);
        }
        run.input_tokens = outcome.input_tokens;
        run.output_tokens = outcome.output_tokens;
        run.exit_code = outcome.exit_status.exit_code;
        run.finished_at = Some(core_task.now_utc_ts());
        run.error_summary = outcome.error_summary.as_deref().map(redact_secrets);
        run.status = if outcome.exit_status.cancelled || outcome.cancelled {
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

        on_worker_finished(
            &core_task,
            run,
            was_resumed,
            outcome.saw_progress,
            start.elapsed(),
            orig_prompt,
            extra_dirs,
        )
        .await;
    });

    Ok(())
    })
}

async fn on_worker_finished(
    core: &Arc<DaemonCore>,
    run: WorkerRunRecord,
    was_resumed: bool,
    saw_progress: bool,
    elapsed: Duration,
    orig_prompt: String,
    extra_read_dirs: Vec<PathBuf>,
) {
    if core
        .scheduler
        .user_cancelled_tasks
        .lock()
        .contains(&run.task_id)
    {
        core.scheduler.pending_race_eval.lock().remove(&run.task_id);
        core.scheduler
            .pending_repair_prompts
            .lock()
            .remove(&run.task_id);
        release_task_lease(core, &run.task_id).await;
        core.notify_scheduler();
        return;
    }

    let Ok(Some(mut task)) = core.store.get_task(&run.task_id) else {
        core.notify_scheduler();
        return;
    };
    if task.orchestration_run_id.is_some() {
        return;
    }

    // Cold-resume safety net for Implementer runs.
    if matches!(run.role, WorkerRunRole::Implementer)
        && was_resumed
        && !saw_progress
        && run.status == WorkerRunStatus::Failed
        && elapsed < Duration::from_secs(COLD_RESUME_SECS)
        && run.attempt <= 2
        && let Ok(Some(project)) = core.store.get_project(&task.project_id)
        && let Ok(bundle) = resolve_or_load_bundle(
            core,
            &project,
            &task,
            WorkerRunRole::Implementer,
            BotRole::Worker,
        )
    {
        let fallback_prompt = format!(
            "Previous resumed session expired immediately. Continue fresh inside the existing worktree.\n\n{orig_prompt}"
        );
        let new_run_id = format!("run-{}", Uuid::new_v4().simple());
        task.active_run_ids = vec![new_run_id.clone()];
        let _ = core.store.upsert_task(task.clone()).await;
        core.emit_event(IpcEvent::TaskUpdated(task.clone()));
        if let Err((_, msg)) = Box::pin(spawn_worker_run(
            core,
            &project,
            &task,
            &bundle,
            SpawnRunParams {
                run_id: new_run_id,
                parent_run_id: Some(run.id),
                attempt: run.attempt + 1,
                role: WorkerRunRole::Implementer,
                engine: run.engine,
                model: run.model,
                effort: run.effort,
                worktree_path: run.worktree_path,
                branch: run.branch,
                extra_read_dirs,
                resume_session_id: None,
                fallback_warning: Some("cold_resume_fallback".into()),
                prompt: fallback_prompt,
                now: core.now_utc_ts(),
            },
        ))
        .await
        {
            escalate_spawn_failure(core, &task, "cold_resume_spawn_failed", &msg).await;
        }
        core.notify_scheduler();
        return;
    }

    match run.role {
        WorkerRunRole::Planner
        | WorkerRunRole::Challenger
        | WorkerRunRole::SpecAuditor
        | WorkerRunRole::AdversarialAuditor
        | WorkerRunRole::HandoffDistiller => {}
        WorkerRunRole::SpecialistReviewer | WorkerRunRole::FinalReviewer => {
            if matches!(task.status, TaskStatus::Reviewing | TaskStatus::RaceJudging) {
                if !matches!(
                    run.status,
                    WorkerRunStatus::Cancelled | WorkerRunStatus::RateLimited
                ) && run.attempt == 1
                    && run.cli_session_id.is_some()
                    && let Ok(Some(project)) = core.store.get_project(&task.project_id)
                    && let Ok(bundle) = resolve_or_load_bundle(
                        core,
                        &project,
                        &task,
                        run.role,
                        BotRole::Reviewer,
                    )
                {
                    let is_race_final = run.role == WorkerRunRole::FinalReviewer
                        && task.execution_mode == TaskExecutionMode::Race;
                    let strict_prompt = format!(
                        "You exited without calling task_review. Call task_review immediately for task {} with structured findings (BLOCKER requires file, line >= 1, and rationale; NIT never blocks){} (or CLI: swarmoo task review --task {} --summary \"<text>\"{} [--approve | --reject --blocker \"<file>:<line>:<rationale>\"] [--nit \"<rationale>\"]).",
                        task.id,
                        if is_race_final {
                            " and winner_candidate (\"a\" or \"b\")"
                        } else {
                            ""
                        },
                        task.id,
                        if is_race_final { " --winner a|b" } else { "" }
                    );
                    let new_run_id = format!("run-{}", Uuid::new_v4().simple());
                    task.active_run_ids.retain(|id| id != &run.id);
                    task.active_run_ids.push(new_run_id.clone());
                    let _ = core.store.upsert_task(task.clone()).await;
                    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
                    if let Err((_, msg)) = Box::pin(spawn_worker_run(
                        core,
                        &project,
                        &task,
                        &bundle,
                        SpawnRunParams {
                            run_id: new_run_id,
                            parent_run_id: Some(run.id),
                            attempt: 2,
                            role: run.role,
                            engine: run.engine,
                            model: run.model,
                            effort: run.effort,
                            worktree_path: run.worktree_path,
                            branch: run.branch,
                            extra_read_dirs,
                            resume_session_id: run.cli_session_id,
                            fallback_warning: run.fallback_warning,
                            prompt: strict_prompt,
                            now: core.now_utc_ts(),
                        },
                    ))
                    .await
                    {
                        escalate_spawn_failure(core, &task, "reviewer_resume_spawn_failed", &msg).await;
                    }
                } else {
                    task.status = TaskStatus::Escalated;
                    task.active_run_ids.clear();
                    let _ = core.store.upsert_task(task.clone()).await;
                    release_task_lease(core, &task.id).await;
                    let transcript = core.scheduler.worker_plain_screen(&run.id).unwrap_or_default();
                    post_user_inbox(
                        core,
                        &task.project_id,
                        InboxCategory::Blocker,
                        json!({
                            "kind": "reviewer_missing_verdict",
                            "task_id": task.id,
                            "run_id": run.id,
                            "transcript": transcript,
                        }),
                    )
                    .await;
                    core.emit_event(IpcEvent::TaskUpdated(task));
                }
            }
        }
        WorkerRunRole::Implementer => {
            if run.status == WorkerRunStatus::Succeeded {
                task.status = TaskStatus::Ratcheting;
                let _ = core.store.upsert_task(task.clone()).await;
                core.emit_event(IpcEvent::TaskUpdated(task));
                let _ = run_ratchets_for_task(core, &run.task_id).await;
            } else {
                task.status = TaskStatus::Escalated;
                task.active_run_ids.clear();
                let _ = core.store.upsert_task(task.clone()).await;
                release_task_lease(core, &task.id).await;
                post_user_inbox(
                    core,
                    &task.project_id,
                    InboxCategory::Blocker,
                    json!({
                        "kind": "worker_run_failed",
                        "task_id": task.id,
                        "run_id": run.id,
                        "status": run.status,
                        "error": run.error_summary,
                    }),
                )
                .await;
                core.emit_event(IpcEvent::TaskUpdated(task));
            }
        }
        WorkerRunRole::RaceCandidateA | WorkerRunRole::RaceCandidateB => {
            handle_race_candidate_finished(core, &mut task, run).await;
        }
    }

    core.notify_scheduler();
}

async fn handle_race_candidate_finished(
    core: &Arc<DaemonCore>,
    task: &mut BlackboardTask,
    run: WorkerRunRecord,
) {
    if core
        .scheduler
        .user_cancelled_tasks
        .lock()
        .contains(&run.task_id)
    {
        core.scheduler.pending_race_eval.lock().remove(&run.task_id);
        return;
    }
    let label = if run.role == WorkerRunRole::RaceCandidateA {
        "a"
    } else {
        "b"
    };
    let mut eval = RaceCandidateEval {
        passed_ratchets: false,
        results: Vec::new(),
        diff_stat: String::new(),
        untrusted_skill_id: None,
    };

    if run.status == WorkerRunStatus::Succeeded
        && let Ok(Some(project)) = core.store.get_project(&task.project_id)
        && let Some(hash) = task.resolved_bundle_hash.as_deref()
        && let Ok(bundle) = core.capabilities.load_bundle(hash)
    {
        let trust_map = load_ratchet_trust_map(core);
        let outcome = core
            .ratchet_executor
            .execute_bundle_ratchets(
                &bundle,
                &run.worktree_path,
                &project.primary_repo_path,
                &task.write_allowlist,
                None,
                &trust_map,
            )
            .await;
        eval.passed_ratchets = outcome.passed;
        eval.untrusted_skill_id = outcome.untrusted_skill_id;
        eval.results = outcome
            .results
            .into_iter()
            .map(|mut r| {
                r.ratchet_id = format!("candidate:{label}/{}", r.ratchet_id);
                r
            })
            .collect();
        if let Ok(out) = run_git(Some(&run.worktree_path), &["diff", "--stat", "HEAD"]) {
            eval.diff_stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
    }

    let (ready_to_judge, evals) = {
        let mut g = core.scheduler.pending_race_eval.lock();
        let entry = g.entry(task.id.clone()).or_default();
        entry.insert(label.to_string(), eval);
        if entry.len() >= 2 {
            (true, g.remove(&task.id).unwrap_or_default())
        } else {
            (false, BTreeMap::new())
        }
    };

    if !ready_to_judge {
        return;
    }

    // Reload fresh task state after awaiting ratchets so concurrent pow_evidence writes survive.
    if let Ok(Some(fresh)) = core.store.get_task(&run.task_id) {
        *task = fresh;
    }

    let all_results: Vec<RatchetResult> = evals
        .values()
        .flat_map(|e| e.results.iter().cloned())
        .collect();
    merge_ratchet_results(task, all_results);

    let runs = core
        .store
        .list_worker_runs(None, Some(&task.id), None, None)
        .unwrap_or_default();
    let mut passing_run_ids = Vec::new();
    for (lbl, ev) in &evals {
        if ev.passed_ratchets {
            let role = if lbl == "a" {
                WorkerRunRole::RaceCandidateA
            } else {
                WorkerRunRole::RaceCandidateB
            };
            if let Some(r) = runs.iter().filter(|r| r.role == role).max_by_key(|r| r.attempt) {
                passing_run_ids.push(r.id.clone());
            }
        }
    }

    if passing_run_ids.is_empty() {
        task.status = TaskStatus::Escalated;
        task.active_run_ids.clear();
        let _ = core.store.upsert_task(task.clone()).await;
        release_task_lease(core, &task.id).await;
        post_user_inbox(
            core,
            &task.project_id,
            InboxCategory::Blocker,
            json!({
                "kind": "race_all_candidates_failed",
                "task_id": task.id,
            }),
        )
        .await;
    } else {
        task.status = TaskStatus::RaceJudging;
        task.active_run_ids = passing_run_ids;
        let _ = core.store.upsert_task(task.clone()).await;
    }
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
}
