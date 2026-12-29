use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use swarmoo_core::orchestration::MilestoneSpec;
use swarmoo_core::{
    AuditLayer, BlackboardTask, BudgetTopUp, CompletionCriterion, EngineKind, FindingAdjudication,
    HandoffKind, InboxCategory, InboxStatus, IpcEvent, MilestoneExecutionMode, MilestoneRecord,
    MilestoneStatus, OrchestrationGenerationRecord, OrchestrationRunDetail,
    OrchestrationRunStatus, OrchestrationStartSpec, OrchestrationStrategy, PauseReason,
    PlanProposal, Project, ProposedRatchet, ProposedRatchetStatus, RatchetSpec, ReviewSeverity,
    RiskLane, SwarmooPaths, TaskExecutionMode, TaskStatus, WorkerRunStatus,
};
use swarmoo_memory::{validate_handoff_for_resume, write_plan_mirror};
use swarmoo_quota::{AccountCandidate, HandoffRequest, select_handoff};
use swarmoo_store::{OrchestrationRunRecord, SwarmooStore};
use swarmoo_worktree::{WorktreeManager, find_checkpoint_commit, run_git};
use uuid::Uuid;

use crate::core::{DaemonCore, err_store};
use crate::lease::normalize_scope;
use crate::orchestrator::audit::{
    default_required_audit_layers_for_run, ensure_layer1_mandatory,
};
use crate::orchestrator::handoff_ops::{
    build_and_validate_handoff, load_and_validate_active_handoff, mirror_plan,
    record_turn_and_maybe_rotate, reject_if_secret, synthesize_failover_handoff,
    validate_hot_budget_preflight,
};
use crate::orchestrator::{
    artifacts_dir_for, cancel_and_confirm_reap, compute_unit_diff_digest, get_run,
    has_global_worker_slot, is_git_project_ready, make_run_id, post_orch_inbox,
    validate_dag_nodes, validate_orch_write_allowlist,
};
use crate::ratchet::FileSnapshot;
use crate::scheduler::EngineRouter;

#[derive(Debug, Clone)]
pub struct TeamworkRuntimeState {
    pub integration_worktree: PathBuf,
    pub inline_ratchets_by_ms: BTreeMap<String, Vec<RatchetSpec>>,
    pub approved_ratchets: Vec<RatchetSpec>,
}

pub fn validate_composition_depth(spec: &MilestoneSpec) -> Result<(), (String, String)> {
    if spec.execution_mode != MilestoneExecutionMode::Swarm && !spec.swarm_tasks.is_empty() {
        return Err((
            "invalid_composition_depth".into(),
            format!(
                "milestone '{}' has execution_mode={:?} and cannot carry nested swarm_tasks",
                spec.id, spec.execution_mode
            ),
        ));
    }
    Ok(())
}

pub async fn start_teamwork(
    core: &Arc<DaemonCore>,
    spec: OrchestrationStartSpec,
    entry_alias: Option<&'static str>,
) -> Result<OrchestrationRunDetail, (String, String)> {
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

    reject_if_secret("objective", &spec.objective)?;
    for (i, c) in spec.constraints.iter().enumerate() {
        reject_if_secret(&format!("constraints[{i}]"), c)?;
    }
    validate_hot_budget_preflight(
        &spec.objective,
        &spec.constraints,
        spec.config.hot_memory_budget,
    )?;

    let is_goal = entry_alias == Some("goal");
    if is_goal && spec.criteria.is_empty() {
        return Err((
            "goal_requires_completion_criterion".into(),
            "goal strategy requires at least one objective CompletionCriterion".into(),
        ));
    }

    let mut config = spec.config.clone();
    config.write_allowlist = validate_orch_write_allowlist(&config.write_allowlist)?;
    config.protected_paths = validate_orch_write_allowlist(&config.protected_paths)?;
    if let Some(ref mut layers) = config.required_audit_layers {
        *layers = ensure_layer1_mandatory(layers.clone());
    }

    let run_id = make_run_id(OrchestrationStrategy::Teamwork);
    let now = core.now_utc_ts();
    let is_git = is_git_project_ready(&project);

    let (integration_wt, branch, base_commit_sha) = if is_git {
        let head = run_git(Some(&project.primary_repo_path), &["rev-parse", "HEAD"])
            .map_err(|e| ("git_error".into(), e.to_string()))?;
        let base_sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
        let wt = core
            .worktrees
            .ensure_orchestration_worktree(
                &project.id,
                &run_id,
                &project.primary_repo_path,
                &base_sha,
            )
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        (wt.path, Some(wt.branch), Some(base_sha))
    } else {
        (project.primary_repo_path.clone(), None, None)
    };

    let (milestone_specs, initial_status) = if is_goal && !config.auto_decompose && spec.milestones.is_empty() {
        let layers = config
            .required_audit_layers
            .clone()
            .unwrap_or_else(|| default_required_audit_layers_for_run(entry_alias, &spec.criteria));
        let ms = MilestoneSpec {
            id: "ms-goal-1".to_string(),
            seq_order: 1,
            title: spec.objective.clone(),
            description: spec.objective.clone(),
            deps: vec![],
            execution_mode: MilestoneExecutionMode::SingleWorker,
            scope: None,
            write_allowlist: config.write_allowlist.clone(),
            protected_paths: config.protected_paths.clone(),
            allow_test_modification: config.allow_test_modification,
            required_audit_layers: Some(layers),
            criteria: spec.criteria.clone(),
            ratchet_ids: spec.inline_ratchets.iter().map(|r| r.id.clone()).collect(),
            inline_ratchets: spec.inline_ratchets.clone(),
            swarm_tasks: vec![],
        };
        (vec![ms], OrchestrationRunStatus::Running)
    } else if !spec.milestones.is_empty() {
        (spec.milestones.clone(), OrchestrationRunStatus::Running)
    } else {
        (Vec::new(), OrchestrationRunStatus::Planning)
    };

    let mut records = Vec::new();
    let mut inline_by_ms: BTreeMap<String, Vec<RatchetSpec>> = BTreeMap::new();
    if !milestone_specs.is_empty() {
        records = build_validated_milestones(
            &run_id,
            entry_alias,
            &milestone_specs,
            &config,
            &[],
            now,
            &mut inline_by_ms,
        )?;
    }

    let plan_approved = !milestone_specs.is_empty() || !config.require_plan_approval;
    let cursor_json = json!({
        "plan_approved": plan_approved,
        "goal_criteria": spec.criteria,
        "trusted_inline_ratchets": spec.inline_ratchets,
        "inline_ratchets_by_ms": inline_by_ms,
        "approved_ratchets": Vec::<RatchetSpec>::new(),
    });
    let rec = OrchestrationRunRecord {
        id: run_id.clone(),
        project_id: project.id.clone(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: entry_alias.map(str::to_string),
        objective: spec.objective,
        constraints: spec.constraints,
        status: initial_status,
        paused_from_status: None,
        paused_cursor_json: Some(cursor_json),
        pause_reason: None,
        stop_reason: None,
        audit_config_version: 1,
        config,
        branch,
        base_commit_sha,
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
    };
    core.store
        .upsert_orchestration_run(rec.clone())
        .await
        .map_err(err_store)?;
    core.store
        .upsert_orchestration_generation(OrchestrationGenerationRecord {
            run_id: run_id.clone(),
            generation: 1,
            milestone_id: None,
            trigger_reason: "initial".into(),
            turns_executed: 0,
            no_progress_streak: 0,
            input_tokens: 0,
            output_tokens: 0,
            started_at: now,
            ended_at: None,
        })
        .await
        .map_err(err_store)?;
    for ms in &records {
        core.store
            .upsert_orchestration_milestone(ms.clone())
            .await
            .map_err(err_store)?;
    }
    persist_milestone_swarm_tasks(core, &run_id, &project.id, is_git, &milestone_specs).await?;

    mirror_plan(core, &rec, &records);
    core.orchestration.teamwork_runtime.lock().insert(
        run_id.clone(),
        TeamworkRuntimeState {
            integration_worktree: integration_wt,
            inline_ratchets_by_ms: inline_by_ms,
            approved_ratchets: Vec::new(),
        },
    );

    let detail = get_run(core, &run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

async fn persist_milestone_swarm_tasks(
    core: &Arc<DaemonCore>,
    run_id: &str,
    project_id: &str,
    is_git: bool,
    specs: &[MilestoneSpec],
) -> Result<(), (String, String)> {
    for s in specs {
        if s.execution_mode != MilestoneExecutionMode::Swarm || s.swarm_tasks.is_empty() {
            continue;
        }
        for t in &s.swarm_tasks {
            let scoped_id = format!("{run_id}:{}:{}", s.id, t.local_task_id);
            if core.store.get_task(&scoped_id).ok().flatten().is_some() {
                continue;
            }
            let allow = validate_orch_write_allowlist(&t.write_allowlist)?;
            let scoped_deps: Vec<String> = t
                .deps
                .iter()
                .map(|d| format!("{run_id}:{}:{d}", s.id))
                .collect();
            let scope = match t.scope.as_deref().map(str::trim) {
                Some(sc) if !sc.is_empty() && sc != "repo-root" => normalize_scope(sc),
                _ if !allow.is_empty() && is_git => {
                    format!("swarm:{run_id}:{}:{}", s.id, t.local_task_id)
                }
                _ => "repo-root".to_string(),
            };
            let status = if scoped_deps.is_empty() {
                TaskStatus::Pending
            } else {
                TaskStatus::Blocked
            };
            let task = BlackboardTask {
                id: scoped_id,
                project_id: project_id.to_string(),
                swarm_id: Some(run_id.to_string()),
                title: t.title.clone(),
                description: t.description.clone(),
                deps: scoped_deps,
                lane: t.lane,
                execution_mode: TaskExecutionMode::Single,
                scope,
                write_allowlist: allow,
                scenarios: vec![],
                prompt_override: None,
                skill_ops: vec![],
                ratchets: t.ratchets.clone(),
                spec_key: None,
                race_engines: vec![],
                active_run_ids: vec![],
                winner_run_id: None,
                resolved_bundle_hash: None,
                assignee_bot_id: None,
                branch: None,
                status,
                pow_status: None,
                pow_evidence_json: None,
                review_rounds: 0,
                ratchet_attempts: 0,
                review_reports: vec![],
                orchestration_run_id: Some(run_id.to_string()),
                milestone_id: Some(s.id.clone()),
                local_task_id: Some(t.local_task_id.clone()),
                criteria: t.criteria.clone(),
            };
            core.store.upsert_task(task.clone()).await.map_err(err_store)?;
            core.emit_event(IpcEvent::TaskUpdated(task));
        }
    }
    Ok(())
}

/// Ensures `TeamworkRuntimeState` exists in RAM, rehydrating inline/approved ratchets and
/// integration worktree path from SQLite after daemon restart.
pub(crate) fn ensure_teamwork_runtime(
    core: &DaemonCore,
    run: &OrchestrationRunRecord,
    project: &Project,
) -> TeamworkRuntimeState {
    if let Some(existing) = core.orchestration.teamwork_runtime.lock().get(&run.id).cloned() {
        return existing;
    }
    let is_git = is_git_project_ready(project);
    let integration_worktree = if is_git {
        let base = run.base_commit_sha.as_deref().unwrap_or("HEAD");
        core.worktrees
            .ensure_orchestration_worktree(&project.id, &run.id, &project.primary_repo_path, base)
            .map(|w| w.path)
            .unwrap_or_else(|_| {
                core.paths
                    .worktree_dir(&project.id, &format!("orch-{}", run.id))
            })
    } else {
        project.primary_repo_path.clone()
    };
    let inline_ratchets_by_ms: BTreeMap<String, Vec<RatchetSpec>> = run
        .paused_cursor_json
        .as_ref()
        .and_then(|c| c.get("inline_ratchets_by_ms"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let approved_ratchets: Vec<RatchetSpec> = core
        .store
        .list_proposed_ratchets(&run.id, Some(ProposedRatchetStatus::Approved))
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.ratchet)
        .collect();
    let rt = TeamworkRuntimeState {
        integration_worktree,
        inline_ratchets_by_ms,
        approved_ratchets,
    };
    core.orchestration
        .teamwork_runtime
        .lock()
        .insert(run.id.clone(), rt.clone());
    rt
}

fn build_validated_milestones(
    run_id: &str,
    entry_alias: Option<&str>,
    specs: &[MilestoneSpec],
    config: &swarmoo_core::OrchestrationConfig,
    existing: &[MilestoneRecord],
    now: i64,
    inline_by_ms: &mut BTreeMap<String, Vec<RatchetSpec>>,
) -> Result<Vec<MilestoneRecord>, (String, String)> {
    let mut dag_nodes = Vec::with_capacity(specs.len());
    let mut seen = HashSet::new();
    for s in specs {
        validate_composition_depth(s)?;
        let id = s.id.trim();
        if id.is_empty() {
            return Err(("invalid_input".into(), "milestone id cannot be empty".into()));
        }
        if !seen.insert(id.to_string()) {
            return Err(("invalid_input".into(), format!("duplicate milestone id '{id}'")));
        }
        reject_if_secret("milestone.title", &s.title)?;
        reject_if_secret("milestone.description", &s.description)?;
        if s.execution_mode == MilestoneExecutionMode::Swarm && !s.swarm_tasks.is_empty() {
            let sub_nodes: Vec<(String, Vec<String>)> = s
                .swarm_tasks
                .iter()
                .map(|t| (t.local_task_id.clone(), t.deps.clone()))
                .collect();
            validate_dag_nodes(&sub_nodes)?;
            for t in &s.swarm_tasks {
                validate_orch_write_allowlist(&t.write_allowlist)?;
            }
        }
        dag_nodes.push((id.to_string(), s.deps.clone()));
    }
    validate_dag_nodes(&dag_nodes)?;

    let existing_by_id: HashMap<&str, &MilestoneRecord> =
        existing.iter().map(|m| (m.id.as_str(), m)).collect();
    let completed_ids: HashSet<&str> = existing
        .iter()
        .filter(|m| m.status == MilestoneStatus::Completed)
        .map(|m| m.id.as_str())
        .collect();

    let mut out = Vec::with_capacity(specs.len());
    for s in specs {
        let allow = validate_orch_write_allowlist(&s.write_allowlist)?;
        let mut protected = validate_orch_write_allowlist(&s.protected_paths)?;
        for p in &config.protected_paths {
            if !protected.contains(p) {
                protected.push(p.clone());
            }
        }
        let layers = ensure_layer1_mandatory(
            s.required_audit_layers
                .clone()
                .or_else(|| config.required_audit_layers.clone())
                .unwrap_or_else(|| default_required_audit_layers_for_run(entry_alias, &s.criteria)),
        );
        let status = if let Some(prev) = existing_by_id
            .get(s.id.as_str())
            .filter(|m| m.status != MilestoneStatus::Cancelled)
        {
            prev.status
        } else if s.deps.iter().all(|d| completed_ids.contains(d.as_str())) {
            MilestoneStatus::Pending
        } else {
            MilestoneStatus::Blocked
        };
        let scope = match s.scope.as_deref().map(str::trim) {
            Some(sc) if !sc.is_empty() && sc != "repo-root" => normalize_scope(sc),
            _ if s.execution_mode == MilestoneExecutionMode::Swarm => format!("ms-swarm:{run_id}:{}", s.id),
            _ => format!("ms:{run_id}:{}", s.id),
        };
        if !s.inline_ratchets.is_empty() {
            inline_by_ms.insert(s.id.clone(), s.inline_ratchets.clone());
        }
        out.push(MilestoneRecord {
            run_id: run_id.to_string(),
            id: s.id.clone(),
            seq_order: s.seq_order,
            title: s.title.clone(),
            description: s.description.clone(),
            deps: s.deps.clone(),
            execution_mode: s.execution_mode,
            scope,
            write_allowlist: allow,
            protected_paths: protected,
            allow_test_modification: s.allow_test_modification,
            required_audit_layers: layers,
            criteria: s.criteria.clone(),
            ratchet_ids: s.ratchet_ids.clone(),
            status,
            audit_attempts: existing_by_id
                .get(s.id.as_str())
                .map(|m| m.audit_attempts)
                .unwrap_or(0),
            audit_base_commit_sha: existing_by_id
                .get(s.id.as_str())
                .and_then(|m| m.audit_base_commit_sha.clone()),
            checkpoint_commit_sha: existing_by_id
                .get(s.id.as_str())
                .and_then(|m| m.checkpoint_commit_sha.clone()),
            worktree_path: existing_by_id
                .get(s.id.as_str())
                .and_then(|m| m.worktree_path.clone()),
            updated_at: now,
        });
    }
    Ok(out)
}

/// Validates and applies (or holds in `AwaitingPlanApproval`) a Planner or Human `PlanProposal`.
pub async fn propose_plan(
    core: &Arc<DaemonCore>,
    principal: &crate::orchestrator::auth::CallerPrincipal,
    run_id: &str,
    proposal: PlanProposal,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if run.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot propose plan on terminal run '{run_id}'"),
        ));
    }
    if run.status == OrchestrationRunStatus::AwaitingPlanApproval
        || (run.status == OrchestrationRunStatus::Paused
            && run.paused_from_status == Some(OrchestrationRunStatus::AwaitingPlanApproval))
    {
        return Err((
            "invalid_state_transition".into(),
            format!("run '{run_id}' is already awaiting initial plan approval"),
        ));
    }
    let plan_approved = run
        .paused_cursor_json
        .as_ref()
        .and_then(|v| v.get("plan_approved"))
        .and_then(|v| v.as_bool())
        .unwrap_or(!run.config.require_plan_approval);
    let existing: Vec<MilestoneRecord> = core
        .store
        .list_orchestration_milestones(run_id)
        .map_err(err_store)?
        .into_iter()
        .filter(|m| plan_approved || m.status != MilestoneStatus::Cancelled)
        .collect();

    let is_planner = matches!(principal, crate::orchestrator::auth::CallerPrincipal::Worker(_));
    let proposed_ids: HashSet<&str> = proposal.milestones.iter().map(|m| m.id.as_str()).collect();
    let spec_by_id: HashMap<&str, &MilestoneSpec> =
        proposal.milestones.iter().map(|m| (m.id.as_str(), m)).collect();

    // Immutability, in-flight protection, and monotonic security floor checks.
    for ex in &existing {
        if ex.status == MilestoneStatus::Completed {
            let Some(new_spec) = spec_by_id.get(ex.id.as_str()) else {
                return Err((
                    "immutable_completed_milestone".into(),
                    format!("completed milestone '{}' cannot be deleted", ex.id),
                ));
            };
            if new_spec.title != ex.title || new_spec.deps != ex.deps || new_spec.criteria != ex.criteria {
                return Err((
                    "immutable_completed_milestone".into(),
                    format!("completed milestone '{}' cannot be modified", ex.id),
                ));
            }
        }
        if matches!(ex.status, MilestoneStatus::Running | MilestoneStatus::Auditing) {
            if !proposed_ids.contains(ex.id.as_str()) {
                return Err((
                    "invalid_state_transition".into(),
                    format!("in-flight milestone '{}' ({:?}) cannot be deleted", ex.id, ex.status),
                ));
            }
            if let Some(new_spec) = spec_by_id.get(ex.id.as_str())
                && (new_spec.title != ex.title || new_spec.deps != ex.deps)
            {
                return Err((
                    "invalid_state_transition".into(),
                    format!("in-flight milestone '{}' ({:?}) cannot be mutated", ex.id, ex.status),
                ));
            }
        }
        if is_planner && let Some(new_spec) = spec_by_id.get(ex.id.as_str()) {
            if !ex.allow_test_modification && new_spec.allow_test_modification {
                return Err((
                    "forbidden_security_downgrade".into(),
                    format!("planner cannot enable allow_test_modification on '{}'", ex.id),
                ));
            }
            if !run.config.protected_paths.iter().all(|p| new_spec.protected_paths.contains(p)) {
                return Err((
                    "forbidden_security_downgrade".into(),
                    format!("planner cannot drop run protected_paths on '{}'", ex.id),
                ));
            }
            for c in &ex.criteria {
                if !new_spec.criteria.contains(c) {
                    return Err((
                        "forbidden_security_downgrade".into(),
                        format!("planner cannot drop existing criterion on '{}'", ex.id),
                    ));
                }
            }
            if let Some(ref new_layers) = new_spec.required_audit_layers {
                for l in &ex.required_audit_layers {
                    if !new_layers.contains(l) {
                        return Err((
                            "forbidden_security_downgrade".into(),
                            format!("planner cannot remove required audit layer {l:?} on '{}'", ex.id),
                        ));
                    }
                }
            }
        }
    }
    if is_planner {
        let trusted_ratchets: Vec<RatchetSpec> = run
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("trusted_inline_ratchets"))
            .and_then(|v| serde_json::from_value::<Vec<RatchetSpec>>(v.clone()).ok())
            .unwrap_or_default();
        for s in &proposal.milestones {
            for r in &s.inline_ratchets {
                if !trusted_ratchets.iter().any(|t| t == r) {
                    return Err((
                        "untrusted_ratchet_origin".into(),
                        format!(
                            "planner cannot attach untrusted inline ratchet '{}' on milestone '{}'; submit via proposed_ratchets for human approval",
                            r.id, s.id
                        ),
                    ));
                }
            }
            for st in &s.swarm_tasks {
                for r in &st.ratchets {
                    if !trusted_ratchets.iter().any(|t| t == r) {
                        return Err((
                            "untrusted_ratchet_origin".into(),
                            format!(
                                "planner cannot attach untrusted swarm task ratchet '{}' on milestone '{}' task '{}'; submit via proposed_ratchets for human approval",
                                r.id, s.id, st.local_task_id
                            ),
                        ));
                    }
                }
            }
            if !run.config.allow_test_modification && s.allow_test_modification {
                return Err((
                    "forbidden_security_downgrade".into(),
                    format!("planner cannot enable allow_test_modification on '{}'", s.id),
                ));
            }
            if let Some(ref req_floor) = run.config.required_audit_layers
                && let Some(ref proposed_layers) = s.required_audit_layers
            {
                for l in req_floor {
                    if !proposed_layers.contains(l) {
                        return Err((
                            "forbidden_security_downgrade".into(),
                            format!("planner cannot downgrade audit layer {l:?} on '{}'", s.id),
                        ));
                    }
                }
            }
        }
    }

    let now = core.now_utc_ts();
    let mut inline_by_ms = BTreeMap::new();
    let mut new_milestones = build_validated_milestones(
        run_id,
        run.entry_alias.as_deref(),
        &proposal.milestones,
        &run.config,
        &existing,
        now,
        &mut inline_by_ms,
    )?;

    // For `goal` alias runs (including `auto_decompose: true`), guarantee original Goal
    // CompletionCriteria are retained and enforced on at least one milestone!
    if run.entry_alias.as_deref() == Some("goal")
        && let Some(goal_criteria) = run
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("goal_criteria"))
            .and_then(|v| serde_json::from_value::<Vec<CompletionCriterion>>(v.clone()).ok())
        && !goal_criteria.is_empty()
        && !new_milestones.is_empty()
    {
        let missing: Vec<CompletionCriterion> = goal_criteria
            .into_iter()
            .filter(|gc| !new_milestones.iter().any(|m| m.criteria.contains(gc)))
            .collect();
        if !missing.is_empty() {
            if let Some(last_ms) = new_milestones
                .iter_mut()
                .max_by(|a, b| a.seq_order.cmp(&b.seq_order).then_with(|| a.id.cmp(&b.id)))
            {
                for mc in missing {
                    if !last_ms.criteria.contains(&mc) {
                        last_ms.criteria.push(mc);
                    }
                }
            }
        }
    }

    // Bind human-supplied trusted inline ratchets (e.g., `swarmoo goal --auto-decompose --ratchet-cmd`)
    // onto any milestone referencing them via `RatchetPass` criteria or `ratchet_ids`.
    if let Some(trusted) = run
        .paused_cursor_json
        .as_ref()
        .and_then(|c| c.get("trusted_inline_ratchets"))
        .and_then(|v| serde_json::from_value::<Vec<RatchetSpec>>(v.clone()).ok())
        && !trusted.is_empty()
    {
        for ms in &mut new_milestones {
            let mut needed_ids: Vec<String> = ms.ratchet_ids.clone();
            for crit in &ms.criteria {
                if let CompletionCriterion::RatchetPass { ratchet_id } = crit
                    && !needed_ids.contains(ratchet_id)
                {
                    needed_ids.push(ratchet_id.clone());
                }
            }
            for rid in needed_ids {
                if let Some(ratchet) = trusted.iter().find(|r| r.id == rid) {
                    if !ms.ratchet_ids.contains(&rid) {
                        ms.ratchet_ids.push(rid.clone());
                    }
                    let entry = inline_by_ms.entry(ms.id.clone()).or_default();
                    if !entry.iter().any(|r| r.id == ratchet.id) {
                        entry.push(ratchet.clone());
                    }
                }
            }
        }
    }

    // Planner-proposed shell commands NEVER auto-execute: route to ProposedRatchet + User Inbox!
    let proposed_by = match principal {
        crate::orchestrator::auth::CallerPrincipal::Human => "human".to_string(),
        crate::orchestrator::auth::CallerPrincipal::Worker(b) => b.worker_run_id.clone(),
    };
    let mut has_new_pending_ratchet = false;
    for draft in proposal.proposed_ratchets {
        let prat_id = format!("prat-{}", &Uuid::new_v4().simple().to_string()[..10]);
        let inbox_item = crate::collab::send_inbox(
            core,
            swarmoo_core::InboxNew {
                scope: swarmoo_core::InboxScope::User,
                project_id: Some(run.project_id.clone()),
                sender_bot_id: None,
                target_bot_id: None,
                category: InboxCategory::Approval,
                priority: swarmoo_core::PRIORITY_ADMIN,
                payload_json: json!({
                    "kind": "proposed_ratchet_approval",
                    "run_id": run.id,
                    "milestone_id": draft.milestone_id,
                    "proposed_ratchet_id": prat_id,
                    "ratchet": draft.ratchet,
                    "rationale": draft.rationale,
                })
                .to_string(),
                pow_evidence_json: None,
            },
        )
        .await?;
        let prat = ProposedRatchet {
            id: prat_id,
            run_id: run.id.clone(),
            milestone_id: draft.milestone_id,
            proposed_by_run_id: proposed_by.clone(),
            ratchet: draft.ratchet,
            rationale: draft.rationale,
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: Some(inbox_item.id),
            resolved_by: None,
            resolved_at: None,
            created_at: now,
        };
        core.store
            .upsert_proposed_ratchet(prat)
            .await
            .map_err(err_store)?;
        has_new_pending_ratchet = true;
    }

    let project = core
        .store
        .get_project(&run.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let is_git = is_git_project_ready(&project);

    // Only treat as dynamic replan AFTER initial plan approval has been recorded.
    let is_replan = plan_approved && !existing.is_empty();
    if is_replan {
        run.audit_config_version = run.audit_config_version.saturating_add(1);
    }

    for ms in &new_milestones {
        core.store
            .upsert_orchestration_milestone(ms.clone())
            .await
            .map_err(err_store)?;
    }
    persist_milestone_swarm_tasks(core, run_id, &project.id, is_git, &proposal.milestones).await?;

    if !inline_by_ms.is_empty() {
        let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
        cursor["inline_ratchets_by_ms"] = json!(inline_by_ms);
        run.paused_cursor_json = Some(cursor);
        let mut g = core.orchestration.teamwork_runtime.lock();
        if let Some(rt) = g.get_mut(run_id) {
            for (k, v) in inline_by_ms {
                rt.inline_ratchets_by_ms.insert(k, v);
            }
        }
    }

    if run.config.require_plan_approval && !plan_approved {
        let inbox_item = crate::collab::send_inbox(
            core,
            swarmoo_core::InboxNew {
                scope: swarmoo_core::InboxScope::User,
                project_id: Some(run.project_id.clone()),
                sender_bot_id: None,
                target_bot_id: None,
                category: InboxCategory::Approval,
                priority: swarmoo_core::PRIORITY_ADMIN,
                payload_json: json!({
                    "kind": "orchestration_plan_approval",
                    "run_id": run.id,
                    "summary": proposal.summary,
                })
                .to_string(),
                pow_evidence_json: None,
            },
        )
        .await?;
        let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
        cursor["plan_approved"] = json!(false);
        cursor["plan_inbox_item_id"] = json!(inbox_item.id);
        run.paused_cursor_json = Some(cursor);
        run.status = OrchestrationRunStatus::AwaitingPlanApproval;
        run.updated_at = now;
        core.store
            .upsert_orchestration_run(run.clone())
            .await
            .map_err(err_store)?;
    } else {
        let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
        cursor["plan_approved"] = json!(true);
        run.paused_cursor_json = Some(cursor);
        if has_new_pending_ratchet {
            run.paused_from_status = Some(OrchestrationRunStatus::Running);
            run.pause_reason = Some(PauseReason::PendingRatchetApproval);
            run.status = OrchestrationRunStatus::Paused;
        } else {
            run.status = OrchestrationRunStatus::Running;
        }
        run.updated_at = now;
        core.store
            .upsert_orchestration_run(run.clone())
            .await
            .map_err(err_store)?;
    }
    mirror_plan(core, &run, &new_milestones);
    let detail = get_run(core, run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

pub async fn approve_plan(
    core: &Arc<DaemonCore>,
    run_id: &str,
    approved: bool,
    note: Option<String>,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if run.status != OrchestrationRunStatus::AwaitingPlanApproval {
        return Err((
            "invalid_state_transition".into(),
            format!("run '{run_id}' is not awaiting plan approval (status={:?})", run.status),
        ));
    }
    let pending_ratchets = core
        .store
        .list_proposed_ratchets(run_id, Some(ProposedRatchetStatus::PendingApproval))
        .unwrap_or_default();
    let inbox_id = run
        .paused_cursor_json
        .as_ref()
        .and_then(|v| v.get("plan_inbox_item_id"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let now = core.now_utc_ts();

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
    let _ = core
        .store
        .approve_plan_and_resolve_inbox(
            run_id,
            Vec::new(),
            next_status,
            approved,
            inbox_id,
            inbox_status,
            note,
            now,
        )
        .await
        .map_err(err_store)?;

    if !approved {
        // Clear unapproved pending milestones on rejection so resubmission re-enters approval cleanly.
        if let Ok(existing_ms) = core.store.list_orchestration_milestones(run_id) {
            for mut ms in existing_ms {
                if ms.status != MilestoneStatus::Completed
                    && ms.status != MilestoneStatus::Cancelled
                {
                    ms.status = MilestoneStatus::Cancelled;
                    ms.updated_at = now;
                    let _ = core.store.upsert_orchestration_milestone(ms).await;
                }
            }
        }
    }

    // Re-read after atomic savepoint so bumped audit_config_version is preserved.
    if let Ok(Some(fresh)) = core.store.get_orchestration_run(run_id) {
        run = fresh;
    }
    let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
    cursor["plan_approved"] = json!(approved);
    run.paused_cursor_json = Some(cursor);
    if approved && !pending_ratchets.is_empty() {
        run.status = OrchestrationRunStatus::Paused;
        run.paused_from_status = Some(OrchestrationRunStatus::Running);
        run.pause_reason = Some(PauseReason::PendingRatchetApproval);
    }
    run.updated_at = now;
    let _ = core.store.upsert_orchestration_run(run).await;

    let detail = get_run(core, run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

pub async fn approve_ratchet(
    core: &Arc<DaemonCore>,
    run_id: &str,
    proposed_ratchet_id: &str,
    approved: bool,
    note: Option<String>,
) -> Result<ProposedRatchet, (String, String)> {
    let target = core
        .store
        .get_proposed_ratchet(proposed_ratchet_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("proposed ratchet not found: {proposed_ratchet_id}"),
            )
        })?;
    if target.run_id != run_id {
        return Err(("not_found".into(), "proposed ratchet belongs to a different run".into()));
    }
    let next_status = if approved {
        ProposedRatchetStatus::Approved
    } else {
        ProposedRatchetStatus::Rejected
    };
    let now = core.now_utc_ts();
    let (resolved, _inbox) = core
        .store
        .resolve_proposed_ratchet_and_inbox(
            proposed_ratchet_id,
            next_status,
            "human",
            now,
            approved,
            note,
        )
        .await
        .map_err(err_store)?;

    if approved {
        let mut g = core.orchestration.teamwork_runtime.lock();
        if let Some(rt) = g.get_mut(run_id) {
            rt.approved_ratchets.push(resolved.ratchet.clone());
        }
    }

    // If paused strictly for PendingRatchetApproval and zero pending ratchets remain, restore!
    let remaining = core
        .store
        .list_proposed_ratchets(run_id, Some(ProposedRatchetStatus::PendingApproval))
        .unwrap_or_default();
    if remaining.is_empty()
        && let Ok(Some(mut run)) = core.store.get_orchestration_run(run_id)
        && run.status == OrchestrationRunStatus::Paused
        && run.pause_reason == Some(PauseReason::PendingRatchetApproval)
    {
        run.status = run
            .paused_from_status
            .take()
            .unwrap_or(OrchestrationRunStatus::Running);
        run.pause_reason = None;
        run.updated_at = now;
        let _ = core.store.upsert_orchestration_run(run).await;
    }

    if let Ok(detail) = get_run(core, run_id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
    }
    core.notify_scheduler();
    Ok(resolved)
}

pub async fn pause_run(
    core: &Arc<DaemonCore>,
    run_id: &str,
    reason: Option<String>,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let _dispatch_guard = core.orchestration.dispatch_lock.lock().await;
    let initial = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if initial.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot pause terminal run '{run_id}'"),
        ));
    }
    if initial.status == OrchestrationRunStatus::Paused {
        return get_run(core, run_id);
    }

    let prev_status = initial.status;
    let active_workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), Some(WorkerRunStatus::Running), None)
        .unwrap_or_default();
    for w in &active_workers {
        core.scheduler.request_cancel(&w.id);
    }
    for w in &active_workers {
        if !cancel_and_confirm_reap(core, &w.id).await {
            return Err((
                "worker_reap_timeout".into(),
                format!("worker '{}' did not finish reaping during pause", w.id),
            ));
        }
    }

    // Re-read after workers finish reaping so post-exit token accounting is preserved.
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if run.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot pause terminal run '{run_id}'"),
        ));
    }
    if run.status == OrchestrationRunStatus::Paused {
        return get_run(core, run_id);
    }

    let now = core.now_utc_ts();
    let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
    if let Some(r) = reason {
        cursor["pause_note"] = json!(r);
    }
    run.paused_from_status = Some(prev_status);
    run.paused_cursor_json = Some(cursor);
    run.pause_reason = Some(PauseReason::UserRequested);
    run.status = OrchestrationRunStatus::Paused;
    run.updated_at = now;
    core.store
        .upsert_orchestration_run(run)
        .await
        .map_err(err_store)?;

    let detail = get_run(core, run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    Ok(detail)
}

#[allow(clippy::too_many_arguments)]
pub async fn resume_run(
    core: &Arc<DaemonCore>,
    run_id: &str,
    steering_note: Option<String>,
    add_constraints: Vec<String>,
    budget_top_up: Option<BudgetTopUp>,
    retry_milestone_id: Option<String>,
) -> Result<OrchestrationRunDetail, (String, String)> {
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if !matches!(
        run.status,
        OrchestrationRunStatus::Paused
            | OrchestrationRunStatus::Escalated
            | OrchestrationRunStatus::StoppedByLimit
    ) {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot resume run '{run_id}' from status {:?}", run.status),
        ));
    }
    if run.pause_reason == Some(PauseReason::PendingRatchetApproval) {
        let pending = core
            .store
            .list_proposed_ratchets(run_id, Some(ProposedRatchetStatus::PendingApproval))
            .unwrap_or_default();
        if !pending.is_empty() {
            return Err((
                "pending_ratchet_approval".into(),
                "resolve pending ProposedRatchet approvals before resuming".into(),
            ));
        }
    }

    if let Some(ref note) = steering_note {
        reject_if_secret("steering_note", note)?;
    }
    for (i, c) in add_constraints.iter().enumerate() {
        reject_if_secret(&format!("add_constraints[{i}]"), c)?;
    }
    let mut candidate_constraints = run.constraints.clone();
    for c in &add_constraints {
        if !c.trim().is_empty() && !candidate_constraints.contains(c) {
            candidate_constraints.push(c.clone());
        }
    }
    validate_hot_budget_preflight(
        &run.objective,
        &candidate_constraints,
        run.config.hot_memory_budget,
    )?;

    if let Some(top) = budget_top_up {
        if let Some(v) = top.extra_rounds {
            run.config.max_rounds = run.config.max_rounds.saturating_add(v);
        }
        if let Some(v) = top.extra_generations {
            run.config.max_generations = run.config.max_generations.saturating_add(v);
        }
        if let Some(v) = top.extra_audit_attempts {
            run.config.max_audit_attempts = run.config.max_audit_attempts.saturating_add(v);
        }
        if let Some(v) = top.extra_wall_clock_secs {
            run.config.max_total_wall_clock_secs = Some(
                run.config
                    .max_total_wall_clock_secs
                    .unwrap_or(0)
                    .saturating_add(v),
            );
        }
        if let Some(v) = top.extra_tokens {
            run.config.max_total_tokens = Some(
                run.config.max_total_tokens.unwrap_or(0).saturating_add(v),
            );
        }
    }

    let constraints_changed = !add_constraints.is_empty();
    if !constraints_changed && run.strategy == OrchestrationStrategy::Teamwork {
        let _ = load_and_validate_active_handoff(core, &run)?;
    }
    run.constraints = candidate_constraints;
    if constraints_changed {
        run.audit_config_version = run.audit_config_version.saturating_add(1);
    }

    let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
    if let Some(note) = steering_note {
        cursor["steering_note"] = json!(note);
    }
    if let Some(ms_id) = retry_milestone_id
        && let Ok(Some(mut ms)) = core.store.get_orchestration_milestone(run_id, &ms_id)
    {
        ms.status = MilestoneStatus::Pending;
        ms.updated_at = core.now_utc_ts();
        let _ = core.store.upsert_orchestration_milestone(ms).await;
    }

    let restored = match run.status {
        OrchestrationRunStatus::Paused => run
            .paused_from_status
            .take()
            .unwrap_or(OrchestrationRunStatus::Running),
        _ => OrchestrationRunStatus::Running,
    };
    run.status = restored;
    run.pause_reason = None;
    run.stop_reason = None;
    run.paused_cursor_json = Some(cursor);
    run.updated_at = core.now_utc_ts();
    core.store
        .upsert_orchestration_run(run.clone())
        .await
        .map_err(err_store)?;

    if constraints_changed
        && let Ok(Some(project)) = core.store.get_project(&run.project_id)
    {
        let wt = core
            .orchestration
            .teamwork_runtime
            .lock()
            .get(run_id)
            .map(|r| r.integration_worktree.clone())
            .unwrap_or_else(|| project.primary_repo_path.clone());
        let _ = synthesize_failover_handoff(core, &run, &project, &wt, None).await;
    }

    let detail = get_run(core, run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

/// Handles provider rate-limit / quota exhaustion strictly via `Hot Handoff` within the current
/// Context Generation (zero generation/round/audit burn).
pub async fn handle_rate_limit_failover(
    core: &Arc<DaemonCore>,
    run_id: &str,
    current_engine: EngineKind,
    resets_at_epoch_secs: Option<i64>,
) -> Result<Option<EngineKind>, (String, String)> {
    handle_rate_limit_failover_for_milestone(core, run_id, None, current_engine, resets_at_epoch_secs)
        .await
}

async fn handle_rate_limit_failover_for_milestone(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_id: Option<&str>,
    current_engine: EngineKind,
    resets_at_epoch_secs: Option<i64>,
) -> Result<Option<EngineKind>, (String, String)> {
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    let project = core
        .store
        .get_project(&run.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates: Vec<AccountCandidate> = EngineRouter::available_candidates(&installed, &quota)
        .into_iter()
        .map(|engine| AccountCandidate {
            engine,
            account_profile: None,
            config_dir: None,
            cost_rank: 0,
        })
        .collect();

    let decision = select_handoff(HandoffRequest {
        current_engine,
        current_profile: None,
        candidates: &candidates,
        snapshot: &quota,
        reserve_percent: 5.0,
        slot: swarmoo_core::ModelSlot::Coder,
        branch: run.branch.as_deref().unwrap_or("main"),
        reason: "rate_limited",
    });

    // Return the rate-limited milestone to a redispatchable Pending state preserving its
    // dirty Worktree and without burning generation or audit attempts.
    if let Some(ms_id) = milestone_id {
        let lease_task = format!("{run_id}:ms:{ms_id}");
        core.scheduler.leases.lock().release_for_task(&lease_task);
        let _ = core.store.release_scope_lease(&lease_task).await;
        if let Ok(Some(mut ms)) = core.store.get_orchestration_milestone(run_id, ms_id)
            && ms.status == MilestoneStatus::Running
        {
            ms.status = MilestoneStatus::Pending;
            ms.updated_at = core.now_utc_ts();
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                run_id: run_id.to_string(),
                milestone: ms,
            });
        }
    }

    match decision {
        Ok(d) => {
            let rt = ensure_teamwork_runtime(core, &run, &project);
            if !d.same_engine {
                let _ = synthesize_failover_handoff(
                    core,
                    &run,
                    &project,
                    &rt.integration_worktree,
                    None,
                )
                .await?;
            }
            let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
            cursor["failover_target_engine"] = json!(d.target_engine);
            if let Some(ms_id) = milestone_id {
                cursor["failover_milestone_id"] = json!(ms_id);
            }
            run.paused_cursor_json = Some(cursor);
            run.updated_at = core.now_utc_ts();
            core.store
                .upsert_orchestration_run(run.clone())
                .await
                .map_err(err_store)?;
            core.notify_scheduler();
            Ok(Some(d.target_engine))
        }
        Err(_) => {
            let prev = run.status;
            run.paused_from_status = Some(prev);
            run.pause_reason = Some(PauseReason::QuotaExhausted {
                resume_after_epoch_secs: resets_at_epoch_secs,
            });
            run.status = OrchestrationRunStatus::Paused;
            run.updated_at = core.now_utc_ts();
            core.store
                .upsert_orchestration_run(run.clone())
                .await
                .map_err(err_store)?;
            if let Ok(detail) = get_run(core, run_id) {
                core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
            }
            Ok(None)
        }
    }
}

/// Auto-wakes `Paused(QuotaExhausted)` runs once `now >= resume_after_epoch_secs` and at least
/// one healthy engine is available.
pub async fn quota_auto_wake_tick(core: &Arc<DaemonCore>, now: i64) {
    let Ok(paused) = core
        .store
        .list_orchestration_runs(None, Some(OrchestrationRunStatus::Paused), None)
    else {
        return;
    };
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let healthy = EngineRouter::available_candidates(&installed, &quota);
    if healthy.is_empty() {
        return;
    }
    for mut run in paused {
        let Some(PauseReason::QuotaExhausted {
            resume_after_epoch_secs,
        }) = run.pause_reason.clone()
        else {
            continue;
        };
        if resume_after_epoch_secs.is_some_and(|ts| now < ts) {
            continue;
        }
        run.status = run
            .paused_from_status
            .take()
            .unwrap_or(OrchestrationRunStatus::Running);
        run.pause_reason = None;
        run.updated_at = now;
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
        if let Ok(detail) = get_run(core, &run.id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
        }
        core.notify_scheduler();
    }
}

/// Terminal Teamwork completion: writes terminal `MilestoneCheckpoint` handoff without burning
/// an extra generation, lands branch (`keep_branch` default or `fast_forward_base` with fallback),
/// releases leases, and posts a User Inbox `Deliverable` card.
pub(crate) async fn complete_teamwork_run(
    core: &Arc<DaemonCore>,
    run: &mut OrchestrationRunRecord,
    project: &Project,
) {
    let wt_path = core
        .orchestration
        .teamwork_runtime
        .lock()
        .get(&run.id)
        .map(|rt| rt.integration_worktree.clone())
        .unwrap_or_else(|| project.primary_repo_path.clone());
    if let Ok(handoff) = build_and_validate_handoff(
        core,
        run,
        project,
        &wt_path,
        run.base_commit_sha.as_deref(),
        None,
        run.current_generation,
        run.current_generation,
        HandoffKind::MilestoneCheckpoint,
        false,
    )
    .await
    {
        let _ = core.store.insert_generation_handoff(handoff).await;
    }

    let landing_status = if let Some(ref br) = run.branch
        && is_git_project_ready(project)
    {
        core.worktrees
            .land_branch(&project.primary_repo_path, br, run.config.merge_policy)
            .ok()
    } else {
        None
    };

    let now = core.now_utc_ts();
    run.status = OrchestrationRunStatus::Completed;
    run.landing_status = landing_status.clone();
    run.finished_at = Some(now);
    run.updated_at = now;
    let _ = core.store.upsert_orchestration_run(run.clone()).await;
    core.orchestration.teamwork_runtime.lock().remove(&run.id);

    post_orch_inbox(
        core,
        &run.project_id,
        InboxCategory::Deliverable,
        json!({
            "kind": "orchestration_deliverable",
            "run_id": run.id,
            "strategy": "teamwork",
            "entry_alias": run.entry_alias,
            "branch": run.branch,
            "landing_status": landing_status,
            "external_artifacts_dir": artifacts_dir_for(core, &run.project_id, &run.id),
        }),
    )
    .await;
    if let Ok(detail) = get_run(core, &run.id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
    }
}

/// Fine-grained 4-phase Boot Crash Reconcile executed in `DaemonCore::init` strictly BEFORE
/// `scheduler.hydrate_leases`:
/// - `Planning`: fails crashed Planner runs and keeps `Planning` queued.
/// - `Running`: preserves dirty Worktree & leases untouched, records fresh recovery digest.
/// - `Rotating`: rolls forward if valid committed rotation handoff exists, else rolls back.
/// - `Auditing`: checks `Swarmoo-Checkpoint` trailer first; else compares `diff_digest` against
///   `AuditSnapshotRef` to preserve intact layer verdicts without burning `audit_attempts`.
pub async fn reconcile_on_boot(
    store: &SwarmooStore,
    _worktrees: &WorktreeManager,
    paths: &SwarmooPaths,
    now: i64,
) -> anyhow::Result<()> {
    let runs = store.list_orchestration_runs(None, None, None)?;
    for mut run in runs {
        if run.status.is_terminal() {
            continue;
        }
        // Mark crashed Running workers for this run as Failed("daemon_restarted").
        let workers =
            store.list_worker_runs_filtered(None, None, Some(&run.id), Some(WorkerRunStatus::Running), None)?;
        for mut w in workers {
            w.status = WorkerRunStatus::Failed;
            w.error_summary = Some("daemon_restarted".into());
            w.finished_at = Some(now);
            let _ = store.upsert_worker_run(w).await;
        }

        // Recover crashed Swarm subtasks (standalone Swarm OR nested Teamwork Swarm milestones).
        if let Ok(tasks) = store.list_tasks_by_orchestration(&run.id, None) {
            for mut task in tasks {
                if matches!(task.status, TaskStatus::InProgress | TaskStatus::Reviewing)
                    || !task.active_run_ids.is_empty()
                {
                    task.active_run_ids.clear();
                    if matches!(task.status, TaskStatus::InProgress | TaskStatus::Reviewing) {
                        task.status = TaskStatus::Pending;
                    }
                    let _ = store.upsert_task(task.clone()).await;
                    let _ = store.release_scope_lease(&task.id).await;
                }
            }
        }

        if run.strategy == OrchestrationStrategy::Boost {
            let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
            cursor["recovered_at"] = json!(now);
            run.paused_cursor_json = Some(cursor);
            run.updated_at = now;
            let _ = store.upsert_orchestration_run(run).await;
            continue;
        }
        if run.strategy == OrchestrationStrategy::Swarm {
            run.updated_at = now;
            let _ = store.upsert_orchestration_run(run).await;
            continue;
        }

        match run.status {
            OrchestrationRunStatus::Planning => {
                // Zero penalty; re-queued cleanly.
                run.updated_at = now;
                let _ = store.upsert_orchestration_run(run).await;
            }
            OrchestrationRunStatus::Rotating => {
                let next_gen = run.current_generation + 1;
                let committed = store.get_rotation_handoff_for_generation(&run.id, next_gen)?;
                let milestones = store.list_orchestration_milestones(&run.id)?;
                let tasks = store.list_tasks_by_orchestration(&run.id, None)?;
                let live_db = swarmoo_memory::LiveDbHandoffState {
                    run_id: run.id.clone(),
                    expected_generation: next_gen,
                    objective: run.objective.clone(),
                    persisted_constraints: run.constraints.clone(),
                    completed_milestone_ids: milestones
                        .iter()
                        .filter(|m| m.status == MilestoneStatus::Completed)
                        .map(|m| m.id.clone())
                        .collect(),
                    all_non_cancelled_milestone_ids: milestones
                        .iter()
                        .filter(|m| m.status != MilestoneStatus::Cancelled)
                        .map(|m| m.id.clone())
                        .collect(),
                    completed_task_ids: tasks
                        .iter()
                        .filter(|t| t.status == TaskStatus::Done)
                        .map(|t| t.id.clone())
                        .collect(),
                    all_non_cancelled_task_ids: tasks
                        .iter()
                        .filter(|t| !(t.status == TaskStatus::Escalated && t.pow_status.as_deref() == Some("cancelled")))
                        .map(|t| t.id.clone())
                        .collect(),
                };
                if let Some(ho) = committed
                    && validate_handoff_for_resume(&ho, &live_db).is_ok()
                {
                    // Roll forward cleanly.
                    let remaining = milestones.iter().any(|m| {
                        !matches!(m.status, MilestoneStatus::Completed | MilestoneStatus::Cancelled)
                    });
                    run.current_generation = next_gen;
                    run.status = if !milestones.is_empty() && !remaining {
                        run.finished_at = Some(now);
                        OrchestrationRunStatus::Completed
                    } else {
                        OrchestrationRunStatus::Running
                    };
                    let ext_dir = paths.orchestration_dir(&run.project_id, &run.id);
                    let _ = swarmoo_memory::write_generation_handoff_mirror(&ext_dir, &ho);
                    let _ = write_plan_mirror(&ext_dir, &run.id, &run.objective, &milestones);
                } else {
                    // Roll back cleanly to current_generation (zero double-increment).
                    run.status = OrchestrationRunStatus::Running;
                }
                run.updated_at = now;
                let _ = store.upsert_orchestration_run(run).await;
            }
            OrchestrationRunStatus::Running | OrchestrationRunStatus::Auditing => {
                // Reconcile persisted milestone execution units regardless of whether run.status
                // was Running or Auditing at crash time.
                let mut milestones = store.list_orchestration_milestones(&run.id)?;
                let project = store.get_project(&run.project_id)?;
                let int_wt = paths.worktree_dir(&run.project_id, &format!("orch-{}", run.id));
                let mut any_still_auditing = false;
                let mut newly_completed_any = false;

                for ms in &mut milestones {
                    match ms.status {
                        MilestoneStatus::Running => {
                            // No worker process survives daemon restart; return to Pending preserving dirty worktree.
                            ms.status = MilestoneStatus::Pending;
                            ms.updated_at = now;
                            let _ = store.upsert_orchestration_milestone(ms.clone()).await;
                            let _ = store
                                .release_scope_lease(&format!("{}:ms:{}", run.id, ms.id))
                                .await;
                        }
                        MilestoneStatus::Auditing => {
                            let attempt = ms.audit_attempts.max(1);
                            let verdicts = store.list_audit_verdicts(&run.id, Some(&ms.id), false)?;
                            let l1 = verdicts
                                .iter()
                                .find(|v| {
                                    v.audit_attempt == attempt
                                        && v.layer == AuditLayer::DeterministicRatchet
                                });
                            // 1. Verify BOTH attempt AND diff_digest on Swarmoo-Checkpoint trailer.
                            let checkpoint_matched = if int_wt.exists()
                                && let Ok(Some((cp_sha, cp))) =
                                    find_checkpoint_commit(&int_wt, &run.id, &ms.id, 1)
                            {
                                let digest_ok = !cp.diff_digest.is_empty()
                                    && l1.is_none_or(|v| v.snapshot.audited_diff_digest == cp.diff_digest);
                                if cp.attempt == attempt && digest_ok {
                                    Some(cp_sha)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(cp_sha) = checkpoint_matched {
                                ms.status = MilestoneStatus::Completed;
                                ms.checkpoint_commit_sha = Some(cp_sha);
                                ms.updated_at = now;
                                let _ = store.upsert_orchestration_milestone(ms.clone()).await;
                                let _ = store
                                    .release_scope_lease(&format!("{}:ms:{}", run.id, ms.id))
                                    .await;
                                newly_completed_any = true;
                                continue;
                            }
                            // 2. Compare live diff_digest against attempt's AuditSnapshotRef.
                            if let Some(l1_verdict) = l1 {
                                let wt = ms
                                    .worktree_path
                                    .clone()
                                    .or_else(|| project.as_ref().map(|p| p.primary_repo_path.clone()));
                                let drifted = if let Some(wt_path) = wt
                                    && let Some(ref base) = ms.audit_base_commit_sha
                                    && wt_path.exists()
                                {
                                    let live_digest = crate::orchestrator::compute_unit_diff_digest(
                                        &wt_path,
                                        Some(base),
                                        None,
                                    );
                                    live_digest != l1_verdict.snapshot.audited_diff_digest
                                        || run.audit_config_version
                                            != l1_verdict.snapshot.audit_config_version
                                } else {
                                    run.audit_config_version
                                        != l1_verdict.snapshot.audit_config_version
                                };
                                if drifted {
                                    let _ = store
                                        .supersede_audit_verdicts(&run.id, &ms.id, Some(attempt))
                                        .await;
                                    ms.status = MilestoneStatus::Pending;
                                    ms.updated_at = now;
                                    let _ = store.upsert_orchestration_milestone(ms.clone()).await;
                                    let _ = store
                                        .release_scope_lease(&format!("{}:ms:{}", run.id, ms.id))
                                        .await;
                                } else {
                                    any_still_auditing = true;
                                }
                            } else {
                                // Missing L1 snapshot -> return milestone to Pending cleanly.
                                ms.status = MilestoneStatus::Pending;
                                ms.updated_at = now;
                                let _ = store.upsert_orchestration_milestone(ms.clone()).await;
                                let _ = store
                                    .release_scope_lease(&format!("{}:ms:{}", run.id, ms.id))
                                    .await;
                            }
                        }
                        _ => {}
                    }
                }

                // Unlock downstream Blocked milestones after checkpoint recovery!
                if newly_completed_any {
                    let completed_ids: HashSet<String> = milestones
                        .iter()
                        .filter(|m| m.status == MilestoneStatus::Completed)
                        .map(|m| m.id.clone())
                        .collect();
                    for cand in &mut milestones {
                        if cand.status == MilestoneStatus::Blocked
                            && cand.deps.iter().all(|d| completed_ids.contains(d))
                        {
                            cand.status = MilestoneStatus::Pending;
                            cand.updated_at = now;
                            let _ = store.upsert_orchestration_milestone(cand.clone()).await;
                        }
                    }
                }

                let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
                cursor["recovered_at"] = json!(now);
                run.paused_cursor_json = Some(cursor);
                let remaining = milestones.iter().any(|m| {
                    !matches!(m.status, MilestoneStatus::Completed | MilestoneStatus::Cancelled)
                });
                if !milestones.is_empty() && !remaining {
                    run.status = OrchestrationRunStatus::Completed;
                    run.finished_at = Some(now);
                } else if any_still_auditing {
                    run.status = OrchestrationRunStatus::Auditing;
                } else {
                    run.status = OrchestrationRunStatus::Running;
                }
                run.updated_at = now;
                let _ = store.upsert_orchestration_run(run).await;
            }
            OrchestrationRunStatus::Paused
            | OrchestrationRunStatus::AwaitingPlanApproval
            | OrchestrationRunStatus::StoppedByLimit
            | OrchestrationRunStatus::Escalated
            | OrchestrationRunStatus::Completed
            | OrchestrationRunStatus::Cancelled => {}
        }
    }
    Ok(())
}

struct AuditInFlightGuard {
    core: Arc<DaemonCore>,
    key: String,
}

impl Drop for AuditInFlightGuard {
    fn drop(&mut self) {
        self.core
            .orchestration
            .auditing_in_flight
            .lock()
            .remove(&self.key);
    }
}

/// Shared entry point transitioning a Milestone into L1 -> L2/L3 Independent Audit.
/// Sets `run.status = Auditing`, runs Layer 1 with non-Git pre-snapshot support, applies
/// `allow_test_modification` L3 elevation, immediately evaluates L1-only milestones, and
/// spawns clean-context heterogeneous L2/L3 auditors.
pub async fn begin_milestone_audit(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_id: &str,
    author_engine: Option<EngineKind>,
) {
    let flight_key = format!("{run_id}:{milestone_id}");
    if !core
        .orchestration
        .auditing_in_flight
        .lock()
        .insert(flight_key.clone())
    {
        return;
    }
    let _flight_guard = AuditInFlightGuard {
        core: Arc::clone(core),
        key: flight_key,
    };

    let Ok(Some(mut run_cur)) = core.store.get_orchestration_run(run_id) else {
        return;
    };
    if run_cur.status.is_terminal() || run_cur.status == OrchestrationRunStatus::Paused {
        return;
    }
    let Ok(Some(proj_cur)) = core.store.get_project(&run_cur.project_id) else {
        return;
    };
    let Ok(Some(mut ms_cur)) = core.store.get_orchestration_milestone(run_id, milestone_id) else {
        return;
    };

    let rt = ensure_teamwork_runtime(core, &run_cur, &proj_cur);
    let mut extra_ratchets = rt
        .inline_ratchets_by_ms
        .get(milestone_id)
        .cloned()
        .unwrap_or_default();
    extra_ratchets.extend(rt.approved_ratchets);

    let ms_wt = ms_cur
        .worktree_path
        .clone()
        .unwrap_or_else(|| proj_cur.primary_repo_path.clone());
    let now = core.now_utc_ts();
    let attempt = ms_cur.audit_attempts + 1;
    ms_cur.audit_attempts = attempt;
    ms_cur.status = MilestoneStatus::Auditing;
    ms_cur.updated_at = now;
    let _ = core
        .store
        .upsert_orchestration_milestone(ms_cur.clone())
        .await;
    // Clear any nested Boost runtime only after `auditing_in_flight` is held AND
    // `MilestoneStatus::Auditing` is persisted so scheduler ticks cannot respawn Boost.
    core.orchestration
        .boost_runtime
        .lock()
        .remove(&format!("{run_id}:ms:{milestone_id}"));
    core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
        run_id: run_id.to_string(),
        milestone: ms_cur.clone(),
    });

    run_cur.status = OrchestrationRunStatus::Auditing;
    run_cur.updated_at = now;
    let _ = core.store.upsert_orchestration_run(run_cur.clone()).await;
    if let Ok(d) = get_run(core, run_id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
    }

    let is_git = is_git_project_ready(&proj_cur);
    let pre_snap = if is_git {
        None
    } else {
        let key = format!("ms:{run_id}:{milestone_id}");
        let existing = core.orchestration.pre_snapshots.lock().get(&key).cloned();
        if existing.is_some() {
            existing
        } else if let Ok(captured) = FileSnapshot::capture(&ms_wt) {
            core.orchestration
                .pre_snapshots
                .lock()
                .insert(key, captured.clone());
            Some(captured)
        } else {
            None
        }
    };
    let Ok((l1_ok, _snap, flag, _sum)) = crate::orchestrator::audit::run_milestone_layer1(
        core,
        &run_cur,
        &proj_cur,
        &ms_cur,
        &ms_wt,
        pre_snap.as_ref(),
        &extra_ratchets,
    )
    .await
    else {
        return;
    };
    if !l1_ok {
        // L1 fast-fail: ZERO L2/L3 auditor tokens spent!
        let _ = crate::orchestrator::audit::evaluate_milestone_completion(
            core, run_id, milestone_id, attempt,
        )
        .await;
        return;
    }

    // Elevate L3 when `allow_test_modification == true` flags test edits on an `[L1, L2]`
    // milestone unless the human explicitly overrode L3 off in `run.config.required_audit_layers`.
    let human_excluded_l3 = run_cur
        .config
        .required_audit_layers
        .as_ref()
        .is_some_and(|layers| !layers.contains(&AuditLayer::AdversarialAudit));
    if flag.is_some()
        && ms_cur.allow_test_modification
        && !ms_cur
            .required_audit_layers
            .contains(&AuditLayer::AdversarialAudit)
        && !human_excluded_l3
    {
        ms_cur
            .required_audit_layers
            .push(AuditLayer::AdversarialAudit);
        ms_cur.updated_at = core.now_utc_ts();
        let _ = core
            .store
            .upsert_orchestration_milestone(ms_cur.clone())
            .await;
        core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
            run_id: run_id.to_string(),
            milestone: ms_cur.clone(),
        });
    }

    let llm_layers: Vec<AuditLayer> = ms_cur
        .required_audit_layers
        .iter()
        .copied()
        .filter(|l| matches!(l, AuditLayer::SpecConformance | AuditLayer::AdversarialAudit))
        .collect();
    if llm_layers.is_empty() {
        // L1-only milestone: invoke authoritative completion gate immediately!
        let _ = crate::orchestrator::audit::evaluate_milestone_completion(
            core, run_id, milestone_id, attempt,
        )
        .await;
        return;
    }

    let mut excluded: Vec<EngineKind> = author_engine.into_iter().collect();
    for layer in llm_layers {
        if let Ok(aud_id) = crate::orchestrator::audit::spawn_milestone_auditor(
            core,
            &run_cur,
            &proj_cur,
            &ms_cur,
            &ms_wt,
            layer,
            attempt,
            &excluded,
            flag.as_ref(),
            core.now_utc_ts(),
        )
        .await
            && let Ok(Some(ar)) = core.store.get_worker_run(&aud_id)
        {
            excluded.push(ar.engine);
        }
    }
}

/// Drives autonomous Teamwork & Goal progression on every scheduler tick:
/// - `Planning`: spawns a clean-context read-only `Planner` Worker if none is active.
/// - `Auditing`: evaluates completion when verdicts are ready, respawns crashed/missing L2/L3
///   auditors without burning `audit_attempts`, or resets drifted snapshots.
/// - `Running`: progresses active nested `Boost`/`Swarm` milestones or selects the single next
///   unblocked `Pending` / `BlockedByAudit` Milestone in `(seq_order, id)` topological order.
pub async fn dispatch_teamwork_runs(core: &Arc<DaemonCore>, now: i64) {
    let Ok(runs) = core.store.list_orchestration_runs(None, None, None) else {
        return;
    };
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    if candidates.is_empty() {
        return;
    }

    for mut run in runs
        .into_iter()
        .filter(|r| r.strategy == OrchestrationStrategy::Teamwork)
    {
        if !matches!(
            run.status,
            OrchestrationRunStatus::Planning
                | OrchestrationRunStatus::Running
                | OrchestrationRunStatus::Auditing
        ) {
            continue;
        }
        let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
            continue;
        };
        let rt = ensure_teamwork_runtime(core, &run, &project);
        let tiering = core.effective_project_tiering(&project);

        // Process Auditing milestones cleanly (prevents deadlocks on L1-only, boot-recovered,
        // resumed, or crashed-auditor milestones). Skip the entire run while any milestone's
        // `begin_milestone_audit` is actively transitioning/running L1 (prevents Races on both
        // `Running` -> `Auditing` handoffs and in-flight L1 execution).
        let run_prefix = format!("{}:", run.id);
        if core
            .orchestration
            .auditing_in_flight
            .lock()
            .iter()
            .any(|k| k.starts_with(&run_prefix))
        {
            continue;
        }
        let Ok(mut milestones) = core.store.list_orchestration_milestones(&run.id) else {
            continue;
        };
        if let Some(ms_aud) = milestones
            .iter()
            .find(|m| m.status == MilestoneStatus::Auditing)
            .cloned()
        {
            let attempt = ms_aud.audit_attempts.max(1);
            let verdicts: Vec<_> = core
                .store
                .list_audit_verdicts(&run.id, Some(&ms_aud.id), false)
                .unwrap_or_default()
                .into_iter()
                .filter(|v| v.audit_attempt == attempt)
                .collect();
            let l1 = verdicts
                .iter()
                .find(|v| v.layer == AuditLayer::DeterministicRatchet);
            let Some(l1_verdict) = l1 else {
                // Missing L1 verdict -> reset milestone to Pending so implementer/L1 re-runs.
                let mut reset_ms = ms_aud.clone();
                reset_ms.status = MilestoneStatus::Pending;
                reset_ms.updated_at = now;
                let _ = core.store.upsert_orchestration_milestone(reset_ms).await;
                let lease_task = format!("{}:ms:{}", run.id, ms_aud.id);
                core.scheduler.leases.lock().release_for_task(&lease_task);
                let _ = core.store.release_scope_lease(&lease_task).await;
                run.status = OrchestrationRunStatus::Running;
                run.updated_at = now;
                let _ = core.store.upsert_orchestration_run(run).await;
                continue;
            };
            let all_layers_present = ms_aud
                .required_audit_layers
                .iter()
                .all(|req| verdicts.iter().any(|v| v.layer == *req && v.snapshot == l1_verdict.snapshot));
            if !l1_verdict.approved || all_layers_present {
                let _ = crate::orchestrator::audit::evaluate_milestone_completion(
                    core, &run.id, &ms_aud.id, attempt,
                )
                .await;
                continue;
            }
            // Check for missing L2/L3 layers that have no live Running auditor worker.
            let active_workers = core
                .store
                .list_worker_runs_filtered(
                    None,
                    None,
                    Some(&run.id),
                    Some(WorkerRunStatus::Running),
                    None,
                )
                .unwrap_or_default();
            let missing_layers: Vec<AuditLayer> = ms_aud
                .required_audit_layers
                .iter()
                .copied()
                .filter(|&layer| {
                    matches!(
                        layer,
                        AuditLayer::SpecConformance | AuditLayer::AdversarialAudit
                    ) && !verdicts
                        .iter()
                        .any(|v| v.layer == layer && v.snapshot == l1_verdict.snapshot)
                })
                .collect();
            let ms_wt = ms_aud
                .worktree_path
                .clone()
                .unwrap_or_else(|| project.primary_repo_path.clone());
            let flag: Option<crate::orchestrator::anti_tamper::TestModificationFlag> = l1_verdict
                .evidence_json
                .get("test_modification_flag")
                .and_then(|v| serde_json::from_value(v.clone()).ok());
            let mut excluded: Vec<EngineKind> = verdicts
                .iter()
                .filter_map(|v| v.auditor_engine)
                .collect();
            for layer in missing_layers {
                if !has_global_worker_slot(core) {
                    break;
                }
                let expected_role = if layer == AuditLayer::SpecConformance {
                    swarmoo_core::WorkerRunRole::SpecAuditor
                } else {
                    swarmoo_core::WorkerRunRole::AdversarialAuditor
                };
                if active_workers
                    .iter()
                    .any(|w| w.milestone_id.as_deref() == Some(&ms_aud.id) && w.role == expected_role)
                {
                    continue;
                }
                let respawn_key = format!("{}:{}:{attempt}:{}", run.id, ms_aud.id, layer.as_str());
                let respawns = {
                    let mut g = core.orchestration.audit_respawn_counts.lock();
                    let c = g.entry(respawn_key).or_insert(0);
                    *c += 1;
                    *c
                };
                if respawns > 2 {
                    // Auditor repeatedly exited without submitting a verdict -> unblock via rework/escalate.
                    let mut fail_ms = ms_aud.clone();
                    fail_ms.status = if attempt >= run.config.max_audit_attempts {
                        MilestoneStatus::Escalated
                    } else {
                        MilestoneStatus::BlockedByAudit
                    };
                    fail_ms.updated_at = now;
                    let _ = core.store.upsert_orchestration_milestone(fail_ms.clone()).await;
                    run.status = if fail_ms.status == MilestoneStatus::Escalated {
                        OrchestrationRunStatus::Escalated
                    } else {
                        OrchestrationRunStatus::Running
                    };
                    run.updated_at = now;
                    let _ = core.store.upsert_orchestration_run(run.clone()).await;
                    core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                        run_id: run.id.clone(),
                        milestone: fail_ms,
                    });
                    if let Ok(d) = get_run(core, &run.id) {
                        core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
                    }
                    break;
                }
                if let Ok(aud_id) = crate::orchestrator::audit::spawn_milestone_auditor(
                    core,
                    &run,
                    &project,
                    &ms_aud,
                    &ms_wt,
                    layer,
                    attempt,
                    &excluded,
                    flag.as_ref(),
                    now,
                )
                .await
                    && let Ok(Some(ar)) = core.store.get_worker_run(&aud_id)
                {
                    excluded.push(ar.engine);
                }
            }
            continue;
        }

        if let Ok(Some(fresh_run)) = core.store.get_orchestration_run(&run.id) {
            if fresh_run.status != run.status {
                continue;
            }
            run = fresh_run;
        }
        let has_live_ms = milestones.iter().any(|m| {
            matches!(
                m.status,
                MilestoneStatus::Pending
                    | MilestoneStatus::Running
                    | MilestoneStatus::Auditing
                    | MilestoneStatus::BlockedByAudit
            )
        });
        let has_escalated_ms = milestones
            .iter()
            .any(|m| m.status == MilestoneStatus::Escalated);
        if !milestones.is_empty() && !has_live_ms && has_escalated_ms {
            run.status = OrchestrationRunStatus::Escalated;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
            if let Ok(d) = get_run(core, &run.id) {
                core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
            }
            continue;
        }
        if run.status == OrchestrationRunStatus::Auditing {
            // No Auditing milestone remains; normalize run back to Running.
            run.status = OrchestrationRunStatus::Running;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
        }

        if !has_global_worker_slot(core) {
            break;
        }

        if run.status == OrchestrationRunStatus::Planning {
            let active = core
                .store
                .list_worker_runs_filtered(
                    None,
                    None,
                    Some(&run.id),
                    Some(WorkerRunStatus::Running),
                    None,
                )
                .unwrap_or_default();
            if !active.is_empty() {
                continue;
            }
            let Some(&engine) = candidates.first() else {
                continue;
            };
            let (model, effort) = crate::scheduler::resolve_model_and_effort_pub(
                &tiering,
                swarmoo_core::ModelSlot::Planner,
                engine,
            );
            let active_handoff_id = match load_and_validate_active_handoff(core, &run) {
                Ok(opt) => opt.map(|h| h.id),
                Err(_) => continue,
            };
            let goal_criteria_note = run
                .paused_cursor_json
                .as_ref()
                .and_then(|c| c.get("goal_criteria"))
                .and_then(|v| v.as_array())
                .filter(|a| !a.is_empty())
                .map(|a| format!("\nMandatory Goal Criteria (must all be satisfied): {}", serde_json::Value::Array(a.clone())))
                .unwrap_or_default();
            let worker_run_id = format!("plan-{}", &Uuid::new_v4().simple().to_string()[..12]);
            let prompt = format!(
                "Plan Teamwork run {} ({}). Submit Milestone DAG via orchestration_propose_plan.\nConstraints: {:?}{}",
                run.id, run.objective, run.constraints, goal_criteria_note
            );
            let task = crate::orchestrator::make_synthetic_task(
                &project.id,
                &format!("{}:planner", run.id),
                &run.objective,
                &prompt,
                &format!("plan:{}", run.id),
                vec![],
                vec![],
                &run.id,
                None,
            );
            let _ = crate::orchestrator::spawn_orchestration_worker(
                core,
                crate::orchestrator::OrchSpawnParams {
                    run_id: worker_run_id,
                    orchestration_run_id: run.id.clone(),
                    milestone_id: None,
                    milestone_scope: None,
                    audit_attempt: None,
                    audit_layer: None,
                    generation: Some(run.current_generation),
                    handoff_id: active_handoff_id,
                    project,
                    task,
                    role: swarmoo_core::WorkerRunRole::Planner,
                    read_only: true,
                    engine,
                    model,
                    effort,
                    fallback_warning: None,
                    worktree_path: rt.integration_worktree.clone(),
                    branch: run.branch.clone(),
                    extra_read_dirs: vec![],
                    resume_session_id: None,
                    parent_run_id: None,
                    attempt: 1,
                    prompt,
                    timeout: None,
                    now,
                },
                |_c, _w, _o, _e| async {},
            )
            .await;
            continue;
        }

        // Running: first check if an active Running milestone is nested Boost or Swarm needing next tick!
        if let Some(running_ms) = milestones
            .iter()
            .find(|m| m.status == MilestoneStatus::Running)
            .cloned()
        {
            let ms_wt = running_ms
                .worktree_path
                .clone()
                .unwrap_or_else(|| project.primary_repo_path.clone());
            match running_ms.execution_mode {
                MilestoneExecutionMode::Swarm => {
                    let tasks = core
                        .store
                        .list_tasks_by_orchestration(&run.id, Some(&running_ms.id))
                        .unwrap_or_default();
                    if tasks.iter().any(|t| t.status == TaskStatus::Escalated) {
                        let mut esc_ms = running_ms.clone();
                        esc_ms.status = MilestoneStatus::Escalated;
                        esc_ms.updated_at = now;
                        let _ = core.store.upsert_orchestration_milestone(esc_ms.clone()).await;
                        run.status = OrchestrationRunStatus::Escalated;
                        run.updated_at = now;
                        let _ = core.store.upsert_orchestration_run(run.clone()).await;
                        core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                            run_id: run.id.clone(),
                            milestone: esc_ms,
                        });
                        if let Ok(d) = get_run(core, &run.id) {
                            core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
                        }
                    } else if !tasks.is_empty() && tasks.iter().all(|t| t.status == TaskStatus::Done) {
                        begin_milestone_audit(core, &run.id, &running_ms.id, None).await;
                    } else {
                        crate::orchestrator::swarm::dispatch_milestone_swarm_tasks(
                            core, &run, &project, &running_ms, &ms_wt, &candidates, now,
                        )
                        .await;
                    }
                }
                MilestoneExecutionMode::Boost => {
                    let mut extra_ratchets = rt
                        .inline_ratchets_by_ms
                        .get(&running_ms.id)
                        .cloned()
                        .unwrap_or_default();
                    extra_ratchets.extend(rt.approved_ratchets.clone());
                    crate::orchestrator::boost::dispatch_nested_boost_milestone(
                        core,
                        &run,
                        &project,
                        &running_ms,
                        &ms_wt,
                        &extra_ratchets,
                        &candidates,
                        now,
                    )
                    .await;
                }
                MilestoneExecutionMode::SingleWorker => {}
            }
            continue;
        }

        // Wait until no active worker is still executing for this run before launching next milestone.
        let active = core
            .store
            .list_worker_runs_filtered(
                None,
                None,
                Some(&run.id),
                Some(WorkerRunStatus::Running),
                None,
            )
            .unwrap_or_default();
        if !active.is_empty() {
            continue;
        }

        // Validate active Generation Handoff before dispatching a new milestone worker (fail closed!).
        let active_handoff_id = match load_and_validate_active_handoff(core, &run) {
            Ok(opt) => opt.map(|h| h.id),
            Err((code, msg)) => {
                let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
                cursor["handoff_error"] = json!(format!("{code}: {msg}"));
                run.paused_cursor_json = Some(cursor);
                run.status = OrchestrationRunStatus::Escalated;
                run.updated_at = now;
                let _ = core.store.upsert_orchestration_run(run.clone()).await;
                post_orch_inbox(
                    core,
                    &run.project_id,
                    InboxCategory::Blocker,
                    json!({
                        "kind": "handoff_validation_failed",
                        "run_id": run.id,
                        "error": format!("{code}: {msg}"),
                    }),
                )
                .await;
                if let Ok(d) = get_run(core, &run.id) {
                    core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
                }
                continue;
            }
        };

        milestones.sort_by(|a, b| a.seq_order.cmp(&b.seq_order).then_with(|| a.id.cmp(&b.id)));
        let Some(mut ms) = milestones
            .into_iter()
            .find(|m| matches!(m.status, MilestoneStatus::Pending | MilestoneStatus::BlockedByAudit))
        else {
            continue;
        };

        let is_git = is_git_project_ready(&project);
        let ms_wt = if is_git {
            let base = run.base_commit_sha.as_deref().unwrap_or("HEAD");
            let Ok(int_handle) = core.worktrees.ensure_orchestration_worktree(
                &project.id,
                &run.id,
                &project.primary_repo_path,
                base,
            ) else {
                continue;
            };
            let Ok(ms_handle) = core
                .worktrees
                .ensure_milestone_worktree(&int_handle, &run.id, &ms.id)
            else {
                continue;
            };
            if ms.audit_base_commit_sha.is_none() {
                if let Ok(out) = run_git(Some(&int_handle.path), &["rev-parse", "HEAD"]) {
                    ms.audit_base_commit_sha =
                        Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
                }
            }
            ms.worktree_path = Some(ms_handle.path.clone());
            ms_handle.path
        } else {
            ms.worktree_path = Some(project.primary_repo_path.clone());
            // Capture pre-dispatch FileSnapshot on non-Git milestones so L1 & audit digest
            // verification never shell out to `git status`.
            let snap_key = format!("ms:{}:{}", run.id, ms.id);
            if !core.orchestration.pre_snapshots.lock().contains_key(&snap_key)
                && let Ok(snap) = FileSnapshot::capture(&project.primary_repo_path)
            {
                core.orchestration.pre_snapshots.lock().insert(snap_key, snap);
            }
            project.primary_repo_path.clone()
        };

        // Branch cleanly on MilestoneExecutionMode::{Swarm, Boost, SingleWorker}!
        if ms.execution_mode == MilestoneExecutionMode::Swarm {
            // Swarm-mode milestones hold ZERO parent coarse ScopeLease; each subtask acquires its own.
            let mut subtasks = core
                .store
                .list_tasks_by_orchestration(&run.id, Some(&ms.id))
                .unwrap_or_default();
            if subtasks.is_empty() {
                // Synthesize a single default leased subtask if none were explicitly listed.
                let default_id = format!("{}:{}:default", run.id, ms.id);
                let default_task = BlackboardTask {
                    id: default_id,
                    project_id: project.id.clone(),
                    swarm_id: Some(run.id.clone()),
                    title: ms.title.clone(),
                    description: ms.description.clone(),
                    deps: vec![],
                    lane: RiskLane::Fast,
                    execution_mode: TaskExecutionMode::Single,
                    scope: if is_git { ms.scope.clone() } else { "repo-root".into() },
                    write_allowlist: ms.write_allowlist.clone(),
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
                    orchestration_run_id: Some(run.id.clone()),
                    milestone_id: Some(ms.id.clone()),
                    local_task_id: Some("default".into()),
                    criteria: ms.criteria.clone(),
                };
                let _ = core.store.upsert_task(default_task.clone()).await;
                subtasks.push(default_task);
            } else if ms.status == MilestoneStatus::BlockedByAudit {
                // Rework after milestone audit rejection: inject parent audit BLOCKERs into
                // affected subtasks (or all subtasks if blockers don't target a specific allowlist).
                let verdicts = core
                    .store
                    .list_audit_verdicts(&run.id, Some(&ms.id), false)
                    .unwrap_or_default();
                let mut blocker_lines = Vec::new();
                let mut blocker_files = Vec::new();
                for v in verdicts
                    .iter()
                    .filter(|v| ms.audit_attempts == 0 || v.audit_attempt == ms.audit_attempts)
                {
                    if v.layer == AuditLayer::DeterministicRatchet && !v.approved {
                        blocker_lines.push(format!("- [L1 Deterministic] {}", v.summary));
                    }
                    for f in &v.findings {
                        if f.severity == ReviewSeverity::Blocker
                            && f.adjudication != Some(FindingAdjudication::Drop)
                        {
                            if let Some(ref fp) = f.file {
                                blocker_files.push(fp.clone());
                            }
                            blocker_lines.push(format!(
                                "- [{:?} BLOCKER] {}:{} — {}",
                                v.layer,
                                f.file.as_deref().unwrap_or("?"),
                                f.line.unwrap_or(0),
                                f.rationale
                            ));
                        }
                    }
                }
                let file_matches = |allow: &[String]| -> bool {
                    if blocker_files.is_empty() || allow.is_empty() {
                        return false;
                    }
                    blocker_files.iter().any(|fp| {
                        allow.iter().any(|pat| {
                            pat == fp
                                || pat
                                    .strip_suffix("/**")
                                    .is_some_and(|dir| fp == dir || fp.starts_with(&format!("{dir}/")))
                        })
                    })
                };
                let targeted_any = subtasks
                    .iter()
                    .any(|t| t.status == TaskStatus::Done && file_matches(&t.write_allowlist));
                let rework_prompt_suffix = if blocker_lines.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n\nActive Parent Milestone Audit Blockers to Resolve:\n{}",
                        blocker_lines.join("\n")
                    )
                };
                for mut t in subtasks {
                    if t.status == TaskStatus::Done
                        && (!targeted_any || file_matches(&t.write_allowlist))
                    {
                        t.status = TaskStatus::Pending;
                        t.active_run_ids.clear();
                        t.ratchet_attempts = 0;
                        t.review_rounds = 0;
                        core.orchestration
                            .swarm_task_repair_counts
                            .lock()
                            .remove(&t.id);
                        if !rework_prompt_suffix.is_empty() {
                            core.orchestration.swarm_task_pending_prompt.lock().insert(
                                t.id.clone(),
                                format!(
                                    "Rework Swarm task {} ({}): {}\n{}\nWrite allowlist: {:?}{}",
                                    t.id,
                                    t.title,
                                    run.objective,
                                    t.description,
                                    t.write_allowlist,
                                    rework_prompt_suffix
                                ),
                            );
                        }
                        let _ = core.store.upsert_task(t).await;
                    }
                }
            }
            ms.status = MilestoneStatus::Running;
            ms.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                run_id: run.id.clone(),
                milestone: ms.clone(),
            });
            crate::orchestrator::swarm::dispatch_milestone_swarm_tasks(
                core, &run, &project, &ms, &ms_wt, &candidates, now,
            )
            .await;
            continue;
        }

        // SingleWorker & Boost acquire the parent milestone ScopeLease.
        let lease_task = format!("{}:ms:{}", run.id, ms.id);
        let lease_scope = if is_git {
            ms.scope.clone()
        } else {
            "repo-root".to_string()
        };
        let Ok(lease) = core.scheduler.leases.lock().try_acquire(
            &project.id,
            &lease_task,
            &run.id,
            &lease_scope,
            &ms.write_allowlist,
            now,
        ) else {
            continue;
        };
        if core.store.acquire_scope_lease(lease).await.is_err() {
            core.scheduler.leases.lock().release_for_task(&lease_task);
            continue;
        }

        let mut extra_ratchets = rt
            .inline_ratchets_by_ms
            .get(&ms.id)
            .cloned()
            .unwrap_or_default();
        extra_ratchets.extend(rt.approved_ratchets.clone());

        if ms.execution_mode == MilestoneExecutionMode::Boost {
            ms.status = MilestoneStatus::Running;
            ms.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                run_id: run.id.clone(),
                milestone: ms.clone(),
            });
            crate::orchestrator::boost::dispatch_nested_boost_milestone(
                core,
                &run,
                &project,
                &ms,
                &ms_wt,
                &extra_ratchets,
                &candidates,
                now,
            )
            .await;
            continue;
        }

        // Prefer persisted failover target engine if available (zero generation/audit burn).
        let failover_pref: Option<EngineKind> = run
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("failover_target_engine"))
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        let Some((engine, model, effort)) = failover_pref
            .filter(|e| candidates.contains(e))
            .map(|e| {
                let (m, ef) = crate::scheduler::resolve_model_and_effort_pub(
                    &tiering,
                    swarmoo_core::ModelSlot::Coder,
                    e,
                );
                (e, m, ef)
            })
            .or_else(|| EngineRouter::select_implementer(&candidates, &tiering))
        else {
            core.scheduler.leases.lock().release_for_task(&lease_task);
            let _ = core.store.release_scope_lease(&lease_task).await;
            continue;
        };
        if failover_pref.is_some()
            && let Some(mut cursor) = run.paused_cursor_json.clone()
            && let Some(obj) = cursor.as_object_mut()
        {
            obj.remove("failover_target_engine");
            obj.remove("failover_milestone_id");
            run.paused_cursor_json = Some(cursor);
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
        }

        // Build implementer prompt including active L1-L3 BLOCKERs, steering_note, and merge conflicts!
        let mut prompt = format!(
            "Execute milestone '{}' ({}) for run {}: {}\nMilestone specification:\n{}\nConstraints: {:?}\nWrite allowlist: {:?}\nCriteria: {:?}",
            ms.id,
            ms.title,
            run.id,
            run.objective,
            ms.description,
            run.constraints,
            ms.write_allowlist,
            ms.criteria
        );
        if let Some(steering) = run
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("steering_note"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            prompt.push_str(&format!("\n\nHuman Steering Note:\n{steering}"));
        }
        if let Some(conflict) = run
            .paused_cursor_json
            .as_ref()
            .and_then(|c| c.get("merge_conflict"))
            .filter(|v| v.get("milestone_id").and_then(|m| m.as_str()) == Some(&ms.id))
            .and_then(|v| v.get("error"))
            .and_then(|e| e.as_str())
        {
            prompt.push_str(&format!("\n\nMerge Conflict to Resolve:\n{conflict}"));
        }
        if ms.status == MilestoneStatus::BlockedByAudit || ms.audit_attempts > 0 {
            let verdicts = core
                .store
                .list_audit_verdicts(&run.id, Some(&ms.id), false)
                .unwrap_or_default();
            let mut blocker_lines = Vec::new();
            for v in verdicts
                .iter()
                .filter(|v| ms.audit_attempts == 0 || v.audit_attempt == ms.audit_attempts)
            {
                if v.layer == AuditLayer::DeterministicRatchet && !v.approved {
                    blocker_lines.push(format!("- [L1 Deterministic] {}", v.summary));
                }
                for f in &v.findings {
                    if f.severity == ReviewSeverity::Blocker
                        && f.adjudication != Some(FindingAdjudication::Drop)
                    {
                        blocker_lines.push(format!(
                            "- [{:?} BLOCKER] {}:{} — {}",
                            v.layer,
                            f.file.as_deref().unwrap_or("?"),
                            f.line.unwrap_or(0),
                            f.rationale
                        ));
                    }
                }
            }
            if !blocker_lines.is_empty() {
                prompt.push_str(&format!(
                    "\n\nActive Audit Blockers to Resolve:\n{}",
                    blocker_lines.join("\n")
                ));
            }
        }

        let prev_snap = if is_git {
            None
        } else {
            core.orchestration
                .pre_snapshots
                .lock()
                .get(&format!("ms:{}:{}", run.id, ms.id))
                .cloned()
        };
        let prev_digest = compute_unit_diff_digest(
            &ms_wt,
            if is_git { ms.audit_base_commit_sha.as_deref() } else { None },
            prev_snap.as_ref(),
        );

        ms.status = MilestoneStatus::Running;
        ms.updated_at = now;
        let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
        core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
            run_id: run.id.clone(),
            milestone: ms.clone(),
        });

        let worker_run_id = format!("msw-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let task = crate::orchestrator::make_synthetic_task(
            &project.id,
            &format!("{}:ms:{}", run.id, ms.id),
            &ms.title,
            &prompt,
            &ms.scope,
            ms.write_allowlist.clone(),
            extra_ratchets.clone(),
            &run.id,
            Some(ms.id.clone()),
        );
        let run_id_cb = run.id.clone();
        let ms_id_cb = ms.id.clone();
        let ms_wt_cb = ms_wt.clone();
        let ms_base_cb = ms.audit_base_commit_sha.clone();
        let spawn_res = crate::orchestrator::spawn_orchestration_worker(
            core,
            crate::orchestrator::OrchSpawnParams {
                run_id: worker_run_id,
                orchestration_run_id: run.id.clone(),
                milestone_id: Some(ms.id.clone()),
                milestone_scope: Some(ms.id.clone()),
                audit_attempt: None,
                audit_layer: None,
                generation: Some(run.current_generation),
                handoff_id: active_handoff_id,
                project: project.clone(),
                task,
                role: swarmoo_core::WorkerRunRole::Implementer,
                read_only: false,
                engine,
                model,
                effort,
                fallback_warning: None,
                worktree_path: ms_wt,
                branch: Some(swarmoo_worktree::orchestration_milestone_branch(&run.id, &ms.id)),
                extra_read_dirs: vec![],
                resume_session_id: None,
                parent_run_id: None,
                attempt: ms.audit_attempts + 1,
                prompt,
                timeout: None,
                now,
            },
            move |c, worker, outcome, _el| async move {
                if worker.status == WorkerRunStatus::Cancelled
                    || outcome.cancelled
                    || outcome.exit_status.cancelled
                {
                    let lease_task = format!("{run_id_cb}:ms:{ms_id_cb}");
                    c.scheduler.leases.lock().release_for_task(&lease_task);
                    let _ = c.store.release_scope_lease(&lease_task).await;
                    if let Ok(Some(mut ms_cur)) =
                        c.store.get_orchestration_milestone(&run_id_cb, &ms_id_cb)
                        && ms_cur.status == MilestoneStatus::Running
                    {
                        ms_cur.status = MilestoneStatus::Pending;
                        ms_cur.updated_at = c.now_utc_ts();
                        let _ = c.store.upsert_orchestration_milestone(ms_cur.clone()).await;
                        c.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                            run_id: run_id_cb.clone(),
                            milestone: ms_cur,
                        });
                    }
                    return;
                }
                if outcome.saw_rate_limit {
                    let _ = handle_rate_limit_failover_for_milestone(
                        &c,
                        &run_id_cb,
                        Some(&ms_id_cb),
                        worker.engine,
                        None,
                    )
                    .await;
                    return;
                }
                // Update generation counters and evaluate RotationEvaluator triggers!
                let after_snap = if is_git {
                    None
                } else {
                    c.orchestration
                        .pre_snapshots
                        .lock()
                        .get(&format!("ms:{run_id_cb}:{ms_id_cb}"))
                        .cloned()
                };
                let after_digest = compute_unit_diff_digest(
                    &ms_wt_cb,
                    if is_git { ms_base_cb.as_deref() } else { None },
                    after_snap.as_ref(),
                );
                let made_progress = after_digest != prev_digest;
                let rotated =
                    record_turn_and_maybe_rotate(&c, &run_id_cb, &worker, made_progress).await;
                if rotated {
                    // Generation rotated cleanly -> reset milestone to Pending so next gen picks it up.
                    let lease_task = format!("{run_id_cb}:ms:{ms_id_cb}");
                    c.scheduler.leases.lock().release_for_task(&lease_task);
                    let _ = c.store.release_scope_lease(&lease_task).await;
                    if let Ok(Some(mut ms_cur)) =
                        c.store.get_orchestration_milestone(&run_id_cb, &ms_id_cb)
                        && ms_cur.status == MilestoneStatus::Running
                    {
                        ms_cur.status = MilestoneStatus::Pending;
                        ms_cur.updated_at = c.now_utc_ts();
                        let _ = c.store.upsert_orchestration_milestone(ms_cur.clone()).await;
                        c.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                            run_id: run_id_cb.clone(),
                            milestone: ms_cur,
                        });
                    }
                    return;
                }
                begin_milestone_audit(&c, &run_id_cb, &ms_id_cb, Some(worker.engine)).await;
            },
        )
        .await;
        if spawn_res.is_err() {
            core.scheduler.leases.lock().release_for_task(&lease_task);
            let _ = core.store.release_scope_lease(&lease_task).await;
            ms.status = MilestoneStatus::Pending;
            ms.updated_at = core.now_utc_ts();
            let _ = core.store.upsert_orchestration_milestone(ms).await;
        }
    }
}
