use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use swarmoo_core::{
    AuditLayer, AuditVerdict, BlackboardTask, BotRole, FindingAdjudication, InboxCategory,
    IpcEvent, MilestoneRecord, OrchestrationRunDetail, OrchestrationRunStatus,
    OrchestrationStartSpec, OrchestrationStrategy, Project, ReviewFinding, ReviewSeverity,
    RiskLane, SwarmBusKind, SwarmStallRecord, TaskExecutionMode, TaskStatus, WorkerRunRecord,
    WorkerRunRole, WorkerRunStatus, ops::validate_audit_verdict,
};
use swarmoo_store::OrchestrationRunRecord;
use swarmoo_worktree::run_git;
use uuid::Uuid;

use crate::core::{DaemonCore, err_store};
use crate::lease::normalize_scope;
use crate::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
use crate::orchestrator::auth::CallerPrincipal;
use crate::orchestrator::bus::post_daemon_bus_message;
use crate::orchestrator::{
    OrchSpawnParams, build_audit_snapshot_ref, cancel_and_confirm_reap, commit_if_dirty_child,
    compute_unit_diff_digest, get_run, global_active_worker_count, is_git_project_ready,
    make_run_id, make_synthetic_task, post_orch_inbox, spawn_orchestration_worker,
    validate_dag_nodes, validate_orch_write_allowlist,
};
use crate::ratchet::FileSnapshot;
use crate::scheduler::{EngineRouter, load_ratchet_trust_map, resolve_or_load_bundle};

const RATCHET_REPAIR_CAP: u32 = 2;

pub async fn start_swarm(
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
    if spec.swarm_tasks.is_empty() {
        return Err((
            "invalid_input".into(),
            "Swarm orchestration requires at least one task".into(),
        ));
    }

    // Validate write_allowlists and 3-color DFS DAG acyclicity before mutating DB/worktrees.
    let mut dag_nodes = Vec::with_capacity(spec.swarm_tasks.len());
    let mut normalized_allowlists = Vec::with_capacity(spec.swarm_tasks.len());
    let mut seen_local = HashSet::new();
    for t in &spec.swarm_tasks {
        let local = t.local_task_id.trim();
        if local.is_empty() {
            return Err(("invalid_input".into(), "local_task_id cannot be empty".into()));
        }
        if !seen_local.insert(local.to_string()) {
            return Err((
                "invalid_input".into(),
                format!("duplicate local_task_id '{local}'"),
            ));
        }
        let allow = validate_orch_write_allowlist(&t.write_allowlist)?;
        normalized_allowlists.push(allow);
        dag_nodes.push((local.to_string(), t.deps.clone()));
    }
    validate_dag_nodes(&dag_nodes)?;

    let mut config = spec.config.clone();
    config.write_allowlist = validate_orch_write_allowlist(&config.write_allowlist)?;
    config.protected_paths = validate_orch_write_allowlist(&config.protected_paths)?;
    if config.max_parallel_workers == 0 {
        config.max_parallel_workers = 1;
    }

    let run_id = make_run_id(OrchestrationStrategy::Swarm);
    let now = core.now_utc_ts();
    let is_git = is_git_project_ready(&project);

    let (branch, base_commit_sha) = if is_git {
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
        (Some(wt.branch), Some(base_sha))
    } else {
        (None, None)
    };

    let rec = OrchestrationRunRecord {
        id: run_id.clone(),
        project_id: project.id.clone(),
        strategy: OrchestrationStrategy::Swarm,
        entry_alias: entry_alias.map(str::to_string),
        objective: spec.objective,
        constraints: spec.constraints,
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        paused_cursor_json: None,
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
        .upsert_orchestration_run(rec)
        .await
        .map_err(err_store)?;

    for (task_spec, allow) in spec.swarm_tasks.into_iter().zip(normalized_allowlists) {
        let scoped_id = format!("{run_id}:{}", task_spec.local_task_id);
        let scoped_deps: Vec<String> = task_spec
            .deps
            .iter()
            .map(|d| format!("{run_id}:{d}"))
            .collect();
        let default_scope = match task_spec.scope.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() && s != "repo-root" => normalize_scope(s),
            _ if !allow.is_empty() && is_git => format!("swarm:{run_id}:{}", task_spec.local_task_id),
            _ => "repo-root".to_string(),
        };
        let status = if scoped_deps.is_empty() {
            TaskStatus::Pending
        } else {
            TaskStatus::Blocked
        };
        let task = BlackboardTask {
            id: scoped_id,
            project_id: project.id.clone(),
            swarm_id: Some(run_id.clone()),
            title: task_spec.title,
            description: task_spec.description,
            deps: scoped_deps,
            lane: task_spec.lane,
            execution_mode: TaskExecutionMode::Single,
            scope: default_scope,
            write_allowlist: allow,
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: task_spec.ratchets,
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
            orchestration_run_id: Some(run_id.clone()),
            milestone_id: None,
            local_task_id: Some(task_spec.local_task_id),
            criteria: task_spec.criteria,
        };
        core.store.upsert_task(task.clone()).await.map_err(err_store)?;
        core.emit_event(IpcEvent::TaskUpdated(task));
    }

    let detail = get_run(core, &run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

pub async fn dispatch_swarm_runs(core: &Arc<DaemonCore>, now: i64) {
    let Ok(runs) = core
        .store
        .list_orchestration_runs(None, Some(OrchestrationRunStatus::Running), None)
    else {
        return;
    };
    let swarm_runs: Vec<OrchestrationRunRecord> = runs
        .into_iter()
        .filter(|r| r.strategy == OrchestrationStrategy::Swarm)
        .collect();
    if swarm_runs.is_empty() {
        return;
    }

    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    if candidates.is_empty() {
        return;
    }
    let global_cap = core.config.lock().scheduler.max_concurrent_workers.max(1);

    // Group active Swarm runs by project_id and rotate round-robin starting after
    // `last_dispatched_project_id` so one busy Swarm never starves other Projects.
    let mut by_project: BTreeMap<String, Vec<OrchestrationRunRecord>> = BTreeMap::new();
    for r in swarm_runs {
        by_project.entry(r.project_id.clone()).or_default().push(r);
    }
    let mut proj_keys: Vec<String> = by_project.keys().cloned().collect();
    if let Some(last_pid) = core.orchestration.last_dispatched_project_id.lock().clone()
        && let Some(pos) = proj_keys.iter().position(|p| p == &last_pid)
    {
        let rot = (pos + 1) % proj_keys.len();
        proj_keys.rotate_left(rot);
    }

    // Track total active workers across legacy + orchestration.
    let mut global_active = global_active_worker_count(core);
    let mut dispatched_any = true;
    while dispatched_any && global_active < global_cap {
        dispatched_any = false;
        for pid in &proj_keys {
            if global_active >= global_cap {
                break;
            }
            let Some(proj_runs) = by_project.get(pid) else {
                continue;
            };
            for run in proj_runs {
                if global_active >= global_cap {
                    break;
                }
                let swarm_cap = global_cap.min(run.config.max_parallel_workers.max(1));
                let Ok(mut tasks) = core.store.list_tasks_by_orchestration(&run.id, None) else {
                    continue;
                };
                let active_in_run = tasks
                    .iter()
                    .filter(|t| !t.active_run_ids.is_empty())
                    .count();
                if active_in_run >= swarm_cap {
                    // Never `break` — allow sibling projects/runs to proceed.
                    continue;
                }
                tasks.sort_by(|a, b| a.id.cmp(&b.id));
                let Some(next_task) = tasks
                    .into_iter()
                    .find(|t| t.status == TaskStatus::Pending && t.active_run_ids.is_empty())
                else {
                    continue;
                };
                let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
                    continue;
                };
                if try_spawn_swarm_task(core, run, &project, next_task, None, &candidates, now)
                    .await
                {
                    global_active += 1;
                    dispatched_any = true;
                    *core.orchestration.last_dispatched_project_id.lock() = Some(pid.clone());
                    break; // advance round-robin to next project after dispatching 1 task
                }
            }
        }
    }
}

/// Dispatches ready subtasks for a nested `MilestoneExecutionMode::Swarm` milestone inside a
/// Teamwork run, branching child worktrees off `ms_wt` and merging back into `ms_wt`.
pub(crate) async fn dispatch_milestone_swarm_tasks(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    ms: &MilestoneRecord,
    ms_wt: &Path,
    candidates: &[swarmoo_core::EngineKind],
    now: i64,
) {
    let global_cap = core.config.lock().scheduler.max_concurrent_workers.max(1);
    let mut global_active = global_active_worker_count(core);
    let swarm_cap = global_cap.min(run.config.max_parallel_workers.max(1));
    let Ok(mut tasks) = core
        .store
        .list_tasks_by_orchestration(&run.id, Some(&ms.id))
    else {
        return;
    };
    if tasks.is_empty() {
        return;
    }
    let active_in_ms = tasks
        .iter()
        .filter(|t| !t.active_run_ids.is_empty())
        .count();
    let mut remaining_slots = swarm_cap.saturating_sub(active_in_ms);
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    for next_task in tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::Pending && t.active_run_ids.is_empty())
    {
        if remaining_slots == 0 || global_active >= global_cap {
            break;
        }
        if try_spawn_swarm_task(core, run, project, next_task, Some(ms_wt), candidates, now).await {
            global_active += 1;
            remaining_slots -= 1;
        }
    }
}

async fn try_spawn_swarm_task(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    mut task: BlackboardTask,
    parent_milestone_wt: Option<&Path>,
    candidates: &[swarmoo_core::EngineKind],
    now: i64,
) -> bool {
    let is_git = is_git_project_ready(project);
    let lease_scope = if is_git {
        task.scope.clone()
    } else {
        // Non-Git snapshot attribution cannot separate concurrent writers safely.
        "repo-root".to_string()
    };
    let worker_run_id = format!("run-{}", Uuid::new_v4().simple());
    let Ok(lease) = core.scheduler.leases.lock().try_acquire(
        &project.id,
        &task.id,
        &worker_run_id,
        &lease_scope,
        &task.write_allowlist,
        now,
    ) else {
        return false;
    };
    if core.store.acquire_scope_lease(lease).await.is_err() {
        core.scheduler.leases.lock().release_for_task(&task.id);
        return false;
    }

    let (worktree_path, branch, base_sha, pre_snapshot) = if is_git {
        let existing_wt = core
            .orchestration
            .swarm_task_worktrees
            .lock()
            .get(&task.id)
            .cloned();
        if let Some((wt_p, br)) = existing_wt {
            let base = core
                .orchestration
                .swarm_task_bases
                .lock()
                .get(&task.id)
                .cloned();
            (wt_p, Some(br), base, None)
        } else {
            let local = task.local_task_id.as_deref().unwrap_or(&task.id);
            let (slug, br) = if let Some(ref ms_id) = task.milestone_id {
                (
                    format!("orch-{}-ms-{ms_id}-t-{local}", run.id),
                    format!("swarmoo/orch/{}-ms-{ms_id}-t-{local}", run.id),
                )
            } else {
                (
                    format!("orch-{}-t-{local}", run.id),
                    format!("swarmoo/orch/{}-t-{local}", run.id),
                )
            };
            let existing_disk_wt = core.paths.worktree_dir(&project.id, &slug);
            if existing_disk_wt.exists() {
                let base_sha = run
                    .base_commit_sha
                    .clone()
                    .unwrap_or_else(|| "HEAD".to_string());
                core.orchestration
                    .swarm_task_bases
                    .lock()
                    .insert(task.id.clone(), base_sha.clone());
                core.orchestration
                    .swarm_task_worktrees
                    .lock()
                    .insert(task.id.clone(), (existing_disk_wt.clone(), br.clone()));
                (existing_disk_wt, Some(br), Some(base_sha), None)
            } else {
                let parent_handle = if let Some(ms_wt_path) = parent_milestone_wt {
                    let ms_id = task.milestone_id.as_deref().unwrap_or("ms");
                    swarmoo_worktree::WorktreeHandle {
                        project_id: project.id.clone(),
                        slug: format!("orch-{}-ms-{ms_id}", run.id),
                        path: ms_wt_path.to_path_buf(),
                        branch: swarmoo_worktree::orchestration_milestone_branch(&run.id, ms_id),
                        primary_repo: project.primary_repo_path.clone(),
                    }
                } else {
                    let run_base = match run.base_commit_sha.as_deref() {
                        Some(b) => b,
                        None => {
                            release_swarm_lease(core, &task.id).await;
                            return false;
                        }
                    };
                    match core.worktrees.ensure_orchestration_worktree(
                        &project.id,
                        &run.id,
                        &project.primary_repo_path,
                        run_base,
                    ) {
                        Ok(h) => h,
                        Err(_) => {
                            release_swarm_lease(core, &task.id).await;
                            return false;
                        }
                    }
                };
                let tip_out = match run_git(Some(&parent_handle.path), &["rev-parse", "HEAD"]) {
                    Ok(o) => o,
                    Err(_) => {
                        release_swarm_lease(core, &task.id).await;
                        return false;
                    }
                };
                let tip_sha = String::from_utf8_lossy(&tip_out.stdout).trim().to_string();
                // Delete any stale merged branch left over from an earlier attempt before forking
                // so `create_child_worktree` always branches freshly from `tip_sha`.
                let _ = run_git(Some(&project.primary_repo_path), &["branch", "-D", &br]);
                let child = match core
                    .worktrees
                    .create_child_worktree(&parent_handle, &slug, &br)
                {
                    Ok(c) => c,
                    Err(_) => {
                        release_swarm_lease(core, &task.id).await;
                        return false;
                    }
                };
                core.orchestration
                    .swarm_task_bases
                    .lock()
                    .insert(task.id.clone(), tip_sha.clone());
                core.orchestration
                    .swarm_task_worktrees
                    .lock()
                    .insert(task.id.clone(), (child.path.clone(), br.clone()));
                (child.path, Some(br), Some(tip_sha), None)
            }
        }
    } else {
        let base_dir = parent_milestone_wt.unwrap_or(&project.primary_repo_path);
        let Ok(snap) = FileSnapshot::capture(base_dir) else {
            release_swarm_lease(core, &task.id).await;
            return false;
        };
        (base_dir.to_path_buf(), None, None, Some(snap))
    };

    if let Some(snap) = pre_snapshot {
        core.orchestration
            .pre_snapshots
            .lock()
            .insert(worker_run_id.clone(), snap);
    }

    let tiering = core.effective_project_tiering(project);
    let last_sess = core
        .orchestration
        .swarm_task_last_session
        .lock()
        .get(&task.id)
        .cloned();
    let (engine, model, effort, resume_sid) = if let Some((prev_eng, prev_sid)) = last_sess
        && candidates.contains(&prev_eng)
    {
        let (m, e) = crate::scheduler::resolve_model_and_effort_pub(
            &tiering,
            swarmoo_core::ModelSlot::Coder,
            prev_eng,
        );
        (prev_eng, m, e, Some(prev_sid))
    } else if let Some((eng, m, e)) = EngineRouter::select_implementer(candidates, &tiering) {
        (eng, m, e, None)
    } else {
        release_swarm_lease(core, &task.id).await;
        return false;
    };

    let custom_prompt = core
        .orchestration
        .swarm_task_pending_prompt
        .lock()
        .remove(&task.id);
    let prompt = custom_prompt.unwrap_or_else(|| {
        format!(
            "Swarm task {} ({}): {}\n{}\nWrite allowlist: {:?}",
            task.id, task.title, run.objective, task.description, task.write_allowlist
        )
    });

    let attempt = task.ratchet_attempts + 1;
    task.status = TaskStatus::InProgress;
    task.active_run_ids = vec![worker_run_id.clone()];
    task.branch = branch.clone();
    let _ = core.store.upsert_task(task.clone()).await;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));

    let run_id_cb = run.id.clone();
    let task_id_cb = task.id.clone();
    let task_id_err = task.id.clone();
    let _ = base_sha;
    let res = spawn_orchestration_worker(
        core,
        OrchSpawnParams {
            run_id: worker_run_id,
            orchestration_run_id: run.id.clone(),
            milestone_id: task.milestone_id.clone(),
            milestone_scope: None,
            audit_attempt: None,
            audit_layer: None,
            generation: Some(run.current_generation),
            handoff_id: None,
            project: project.clone(),
            task,
            role: WorkerRunRole::Implementer,
            read_only: false,
            engine,
            model,
            effort,
            fallback_warning: None,
            worktree_path,
            branch,
            extra_read_dirs: vec![],
            resume_session_id: resume_sid,
            parent_run_id: None,
            attempt,
            prompt,
            timeout: None,
            now,
        },
        move |c, worker, _out, _el| async move {
            on_swarm_task_worker_finished(&c, &run_id_cb, &task_id_cb, worker).await;
        },
    )
    .await;

    if res.is_err() {
        release_swarm_lease(core, &task_id_err).await;
        if let Ok(Some(mut t)) = core.store.get_task(&task_id_err) {
            t.status = TaskStatus::Pending;
            t.active_run_ids.clear();
            let _ = core.store.upsert_task(t).await;
        }
        return false;
    }
    true
}

async fn on_swarm_task_worker_finished(
    core: &Arc<DaemonCore>,
    run_id: &str,
    task_id: &str,
    worker: WorkerRunRecord,
) {
    if let Some(ref sid) = worker.cli_session_id {
        core.orchestration
            .swarm_task_last_session
            .lock()
            .insert(task_id.to_string(), (worker.engine, sid.clone()));
    }

    let Ok(Some(run)) = core.store.get_orchestration_run(run_id) else {
        return;
    };
    if run.status.is_terminal() {
        release_swarm_lease(core, task_id).await;
        return;
    }
    let Ok(Some(mut task)) = core.store.get_task(task_id) else {
        release_swarm_lease(core, task_id).await;
        return;
    };
    if task.status == TaskStatus::Escalated || task.status == TaskStatus::Done {
        release_swarm_lease(core, task_id).await;
        return;
    }

    // If Stall Monitor queued unanswered-mention follow-ups while this worker was mid-turn,
    // drain them and re-dispatch a session-resumed turn cleanly BEFORE finalizing.
    let followups = core
        .orchestration
        .pending_mention_followups
        .lock()
        .remove(task_id)
        .unwrap_or_default();
    if !followups.is_empty() && worker.status != WorkerRunStatus::Cancelled {
        core.orchestration.swarm_task_pending_prompt.lock().insert(
            task_id.to_string(),
            format!(
                "Respond to pending Swarm Bus mentions before finishing:\n{}",
                followups.join("\n")
            ),
        );
        task.status = TaskStatus::Pending;
        task.active_run_ids.clear();
        let _ = core.store.upsert_task(task.clone()).await;
        core.emit_event(IpcEvent::TaskUpdated(task));
        release_swarm_lease(core, task_id).await;
        core.notify_scheduler();
        return;
    }

    if worker.status == WorkerRunStatus::Cancelled {
        let pre_snap = core.orchestration.pre_snapshots.lock().remove(&worker.id);
        let _ = pre_snap;
        task.active_run_ids.clear();
        // Leave status untouched if stall monitor already escalated it; otherwise re-queue cleanly.
        if task.status == TaskStatus::InProgress {
            task.status = TaskStatus::Pending;
        }
        let _ = core.store.upsert_task(task.clone()).await;
        core.emit_event(IpcEvent::TaskUpdated(task));
        release_swarm_lease(core, task_id).await;
        core.notify_scheduler();
        return;
    }

    let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
        release_swarm_lease(core, task_id).await;
        return;
    };
    let is_git = is_git_project_ready(&project);
    let base_sha = core.orchestration.swarm_task_bases.lock().get(task_id).cloned();
    let pre_snap = core.orchestration.pre_snapshots.lock().remove(&worker.id);
    let bundle = match resolve_or_load_bundle(
        core,
        &project,
        &task,
        WorkerRunRole::Implementer,
        BotRole::Worker,
    ) {
        Ok(b) => b,
        Err((code, msg)) => {
            escalate_swarm_task(core, &run, &mut task, &format!("{code}: {msg}")).await;
            return;
        }
    };
    let trust = load_ratchet_trust_map(core);
    let l1 = execute_layer1_audit(
        &core.ratchet_executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: &worker.worktree_path,
            primary_repo: &project.primary_repo_path,
            audit_base_commit_sha: if is_git { base_sha.as_deref() } else { None },
            write_allowlist: &task.write_allowlist,
            protected_paths: &run.config.protected_paths,
            allow_test_modification: run.config.allow_test_modification,
            pre_snapshot: if is_git { None } else { pre_snap.as_ref() },
            trust_map: &trust,
            criteria: &task.criteria,
            store: Some(core.store()),
            project_id: Some(&project.id),
        },
    )
    .await;

    if !l1.passed {
        let repairs = {
            let mut g = core.orchestration.swarm_task_repair_counts.lock();
            let c = g.entry(task_id.to_string()).or_insert(0);
            *c += 1;
            *c
        };
        let summary = l1
            .results
            .iter()
            .filter(|r| r.exit_code != 0 || r.timed_out)
            .map(|r| format!("{}: {}", r.ratchet_id, r.summary))
            .collect::<Vec<_>>()
            .join("; ");
        if repairs < RATCHET_REPAIR_CAP {
            core.orchestration.swarm_task_pending_prompt.lock().insert(
                task_id.to_string(),
                format!("Layer 1 failed on task {task_id}; fix and retry:\n{summary}"),
            );
            task.status = TaskStatus::Pending;
            task.active_run_ids.clear();
            task.ratchet_attempts = repairs;
            let _ = core.store.upsert_task(task.clone()).await;
            core.emit_event(IpcEvent::TaskUpdated(task));
            release_swarm_lease(core, task_id).await;
            core.notify_scheduler();
        } else {
            escalate_swarm_task(core, &run, &mut task, &format!("Layer 1 failed: {summary}"))
                .await;
        }
        return;
    }

    // L1 passed: RiskLane::Standard/Full require a read-only clean-context review gate before merge!
    if matches!(task.lane, RiskLane::Standard | RiskLane::Full) {
        let scope_key = task
            .local_task_id
            .clone()
            .unwrap_or_else(|| task.id.clone());
        let attempt = task.review_rounds + 1;
        let snapshot = build_audit_snapshot_ref(
            &worker.worktree_path,
            if is_git { base_sha.as_deref() } else { None },
            if is_git { None } else { pre_snap.as_ref() },
            run.audit_config_version,
        );
        if let Some(snap) = pre_snap {
            core.orchestration
                .pre_snapshots
                .lock()
                .insert(format!("swarm-review:{}", task.id), snap);
        }
        let now = core.now_utc_ts();
        let l1_verdict = AuditVerdict {
            id: format!("av-{}-{scope_key}-a{attempt}-l1", run.id),
            run_id: run.id.clone(),
            milestone_scope: scope_key.clone(),
            audit_attempt: attempt,
            layer: AuditLayer::DeterministicRatchet,
            snapshot,
            superseded: false,
            auditor_run_id: None,
            auditor_engine: None,
            approved: true,
            winner_candidate: None,
            summary: "Layer 1 passed".into(),
            findings: vec![],
            evidence_json: json!({
                "changed_paths": l1.changed_paths,
                "ratchet_results": l1.results,
                "criterion_results": l1.criterion_results,
            }),
            created_at: now,
        };
        let _ = core.store.upsert_audit_verdict(l1_verdict).await;
        core.emit_event(IpcEvent::OrchestrationAuditRecorded {
            run_id: run.id.clone(),
            milestone_scope: scope_key.clone(),
            layer: AuditLayer::DeterministicRatchet,
            attempt,
            approved: true,
        });

        task.status = TaskStatus::Reviewing;
        task.review_rounds = attempt;
        task.active_run_ids.clear();
        let _ = core.store.upsert_task(task.clone()).await;
        core.emit_event(IpcEvent::TaskUpdated(task.clone()));

        let installed = core.cli_probe.installed_engines();
        let quota = core.last_quota.lock().clone();
        let candidates = EngineRouter::available_candidates(&installed, &quota);
        let tiering = core.effective_project_tiering(&project);
        if let Some((rev_eng, rev_model, rev_effort, warning)) =
            EngineRouter::select_reviewer(&candidates, worker.engine, &tiering)
        {
            let rev_run_id = format!("rev-{}", &Uuid::new_v4().simple().to_string()[..12]);
            let guidance = if attempt > 1 {
                "Re-review attempt: verify prior BLOCKERs are fixed without regressions; approve once prior blockers are resolved and the task specification is met (put minor hardening or exotic edge cases under NIT)."
            } else {
                "Evaluate strictly against the stated task specification and constraints (flag only real spec violations or concrete correctness bugs as BLOCKER; put minor hardening or exotic edge cases under NIT)."
            };
            let prompt = format!(
                "Clean-room {:?} review for Swarm task '{}' ({}) in run {} (attempt {attempt}).\nRun objective: {}\nConstraints: {:?}\nTask specification:\n{}\nTask write_allowlist: {:?}\n{}\nSubmit verdict via orchestration_audit_submit (milestone_scope='{}', layer='spec_conformance').",
                task.lane,
                task.id,
                task.title,
                run.id,
                run.objective,
                run.constraints,
                task.description,
                task.write_allowlist,
                guidance,
                scope_key
            );
            let rev_task = make_synthetic_task(
                &project.id,
                &format!("{}:review", task.id),
                &task.title,
                &prompt,
                &format!("review:{}", task.id),
                vec![],
                vec![],
                &run.id,
                task.milestone_id.clone(),
            );
            let _ = spawn_orchestration_worker(
                core,
                OrchSpawnParams {
                    run_id: rev_run_id,
                    orchestration_run_id: run.id.clone(),
                    milestone_id: task.milestone_id.clone(),
                    milestone_scope: Some(scope_key),
                    audit_attempt: Some(attempt),
                    audit_layer: Some(AuditLayer::SpecConformance),
                    generation: Some(run.current_generation),
                    handoff_id: None,
                    project: project.clone(),
                    task: rev_task,
                    role: WorkerRunRole::SpecAuditor,
                    read_only: true,
                    engine: rev_eng,
                    model: rev_model,
                    effort: rev_effort,
                    fallback_warning: warning,
                    worktree_path: worker.worktree_path.clone(),
                    branch: worker.branch.clone(),
                    extra_read_dirs: vec![],
                    resume_session_id: None,
                    parent_run_id: Some(worker.id.clone()),
                    attempt,
                    prompt,
                    timeout: None,
                    now,
                },
                |c, _w, _o, _e| async move {
                    c.notify_scheduler();
                },
            )
            .await;
        }
        return;
    }

    finalize_swarm_task_merge_and_complete(core, &run, &project, task, is_git).await;
}

/// Validates and records a clean-room Reviewer verdict for a `Standard`/`Full` Swarm subtask,
/// merging & completing on approval or triggering 1x rework / escalation on active `BLOCKER`s.
#[allow(clippy::too_many_arguments)]
pub async fn submit_swarm_task_review_verdict(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    milestone_scope: &str,
    layer: AuditLayer,
    approved: bool,
    summary: String,
    mut findings: Vec<ReviewFinding>,
) -> Result<AuditVerdict, (String, String)> {
    let CallerPrincipal::Worker(binding) = principal else {
        return Err((
            "untrusted_audit_origin".into(),
            "Swarm task review requires an assigned reviewer worker token".into(),
        ));
    };
    if let Err(err) = validate_audit_verdict(approved, &findings) {
        return Err((err.code().into(), format!("{err:?}")));
    }
    if findings
        .iter()
        .any(|f| f.adjudication.is_some() || f.adjudication_note.is_some())
    {
        return Err((
            "forbidden_worker_action".into(),
            "workers cannot pre-set finding adjudication or adjudication_note".into(),
        ));
    }
    if binding.clean_profile_dir.is_none() {
        return Err((
            "untrusted_audit_origin".into(),
            "reviewer must run with clean context (resume_session_id = None)".into(),
        ));
    }
    let run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    let project = core
        .store
        .get_project(&run.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let tasks = core
        .store
        .list_tasks_by_orchestration(run_id, None)
        .map_err(err_store)?;
    let mut task = tasks
        .into_iter()
        .find(|t| t.local_task_id.as_deref() == Some(milestone_scope) || t.id == milestone_scope)
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("swarm task '{milestone_scope}' not found in run '{run_id}'"),
            )
        })?;
    let attempt = binding.audit_attempt.unwrap_or_else(|| task.review_rounds.max(1));
    if task.review_rounds > 0 && attempt != task.review_rounds {
        return Err((
            "untrusted_audit_origin".into(),
            format!(
                "stale reviewer attempt {attempt} does not match current round {}",
                task.review_rounds
            ),
        ));
    }

    let all_workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), None, None)
        .map_err(err_store)?;
    let reviewer_rec = all_workers
        .iter()
        .find(|w| w.id == binding.worker_run_id)
        .ok_or_else(|| ("untrusted_audit_origin".into(), "reviewer worker run missing".into()))?;
    for w in &all_workers {
        if w.id == binding.worker_run_id {
            continue;
        }
        if w.task_id == task.id
            && !w.read_only
            && let Some(ref rsid) = reviewer_rec.cli_session_id
            && w.cli_session_id.as_deref() == Some(rsid.as_str())
        {
            return Err((
                "untrusted_audit_origin".into(),
                "reviewer cli_session_id collides with task author".into(),
            ));
        }
    }

    let verdicts = core
        .store
        .list_audit_verdicts(run_id, Some(milestone_scope), false)
        .map_err(err_store)?;
    let Some(l1) = verdicts
        .iter()
        .find(|v| v.audit_attempt == attempt && v.layer == AuditLayer::DeterministicRatchet)
        .cloned()
    else {
        return Err((
            "invalid_state_transition".into(),
            "missing Layer 1 snapshot for swarm task review".into(),
        ));
    };

    let is_git = is_git_project_ready(&project);
    let wt_path = core
        .orchestration
        .swarm_task_worktrees
        .lock()
        .get(&task.id)
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let base_sha = core
        .orchestration
        .swarm_task_bases
        .lock()
        .get(&task.id)
        .cloned();
    let pre_snap = core
        .orchestration
        .pre_snapshots
        .lock()
        .get(&format!("swarm-review:{}", task.id))
        .cloned();
    let live_digest = compute_unit_diff_digest(
        &wt_path,
        if is_git { base_sha.as_deref() } else { None },
        if is_git { None } else { pre_snap.as_ref() },
    );
    if live_digest != l1.snapshot.audited_diff_digest
        || run.audit_config_version != l1.snapshot.audit_config_version
    {
        let _ = core
            .store
            .supersede_audit_verdicts(run_id, milestone_scope, Some(attempt))
            .await;
        return Err((
            "handoff_validation_failed".into(),
            "swarm task worktree or audit_config_version drifted since Layer 1 snapshot".into(),
        ));
    }

    for f in &mut findings {
        f.adjudication = if f.severity == ReviewSeverity::Blocker {
            Some(FindingAdjudication::Accept)
        } else {
            None
        };
        f.adjudication_note = None;
    }
    let active_blockers = crate::orchestrator::audit::count_active_blockers(&findings);
    let verdict = AuditVerdict {
        id: format!("av-{run_id}-{milestone_scope}-a{attempt}-{}", layer.as_str()),
        run_id: run_id.to_string(),
        milestone_scope: milestone_scope.to_string(),
        audit_attempt: attempt,
        layer,
        snapshot: l1.snapshot.clone(),
        superseded: false,
        auditor_run_id: Some(binding.worker_run_id.clone()),
        auditor_engine: Some(reviewer_rec.engine),
        approved: active_blockers == 0,
        winner_candidate: None,
        summary: summary.clone(),
        findings,
        evidence_json: json!({ "active_blockers": active_blockers }),
        created_at: core.now_utc_ts(),
    };
    core.store
        .upsert_audit_verdict(verdict.clone())
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: run_id.to_string(),
        milestone_scope: milestone_scope.to_string(),
        layer,
        attempt,
        approved: verdict.approved,
    });

    let max_review_rounds = run.config.max_rounds.clamp(2, 5);
    if active_blockers == 0 {
        core.orchestration
            .pre_snapshots
            .lock()
            .remove(&format!("swarm-review:{}", task.id));
        finalize_swarm_task_merge_and_complete(core, &run, &project, task, is_git).await;
    } else if task.review_rounds < max_review_rounds {
        let blocker_lines: Vec<String> = verdict
            .findings
            .iter()
            .filter(|f| {
                f.severity == ReviewSeverity::Blocker
                    && f.adjudication != Some(FindingAdjudication::Drop)
            })
            .map(|f| {
                format!(
                    "- {}:{} — {}",
                    f.file.as_deref().unwrap_or("<general>"),
                    f.line.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                    f.rationale
                )
            })
            .collect();
        let findings_block = if blocker_lines.is_empty() {
            String::new()
        } else {
            format!("\n\nFindings:\n{}", blocker_lines.join("\n"))
        };
        core.orchestration.swarm_task_pending_prompt.lock().insert(
            task.id.clone(),
            format!(
                "Reviewer rejected task {} with blockers:\n{summary}{findings_block}",
                task.id
            ),
        );
        task.status = TaskStatus::Pending;
        task.active_run_ids.clear();
        let _ = core.store.upsert_task(task.clone()).await;
        core.emit_event(IpcEvent::TaskUpdated(task.clone()));
        release_swarm_lease(core, &task.id).await;
        core.notify_scheduler();
    } else {
        escalate_swarm_task(
            core,
            &run,
            &mut task,
            &format!("review blockers exceeded {max_review_rounds}-round cap: {summary}"),
        )
        .await;
    }
    Ok(verdict)
}

/// Evaluates Swarm subtask completion after a human `Drop`s remaining review `BLOCKER`s.
pub(crate) async fn evaluate_swarm_task_adjudication(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_scope: &str,
    audit_attempt: u32,
) -> Result<(), (String, String)> {
    let Ok(Some(run)) = core.store.get_orchestration_run(run_id) else {
        return Ok(());
    };
    let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
        return Ok(());
    };
    let tasks = core
        .store
        .list_tasks_by_orchestration(run_id, None)
        .unwrap_or_default();
    let Some(task) = tasks
        .into_iter()
        .find(|t| t.local_task_id.as_deref() == Some(milestone_scope) || t.id == milestone_scope)
    else {
        return Ok(());
    };
    if task.status == TaskStatus::Done {
        return Ok(());
    }
    let verdicts: Vec<AuditVerdict> = core
        .store
        .list_audit_verdicts(run_id, Some(milestone_scope), false)
        .unwrap_or_default()
        .into_iter()
        .filter(|v| v.audit_attempt == audit_attempt)
        .collect();
    let Some(l1) = verdicts
        .iter()
        .find(|v| v.layer == AuditLayer::DeterministicRatchet && v.approved)
    else {
        return Ok(());
    };
    let Some(rev) = verdicts.iter().find(|v| {
        matches!(
            v.layer,
            AuditLayer::SpecConformance | AuditLayer::AdversarialAudit
        ) && v.snapshot == l1.snapshot
    }) else {
        return Ok(());
    };
    if crate::orchestrator::audit::count_active_blockers(&rev.findings) == 0 {
        let is_git = is_git_project_ready(&project);
        finalize_swarm_task_merge_and_complete(core, &run, &project, task, is_git).await;
    }
    Ok(())
}

async fn finalize_swarm_task_merge_and_complete(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    mut task: BlackboardTask,
    is_git: bool,
) {
    let task_id = task.id.clone();
    let run_id = run.id.as_str();
    let parent_ms_id = task.milestone_id.clone();

    // L1 (+ review) passed: integrate child worktree into integration/milestone worktree (NEVER primary_repo!).
    if is_git {
        let Some((child_wt, child_br)) = core
            .orchestration
            .swarm_task_worktrees
            .lock()
            .get(&task_id)
            .cloned()
        else {
            escalate_swarm_task(core, run, &mut task, "missing child worktree metadata").await;
            return;
        };
        let child_head = match commit_if_dirty_child(&child_wt, &task_id) {
            Ok(sha) => sha,
            Err((code, msg)) => {
                escalate_swarm_task(core, run, &mut task, &format!("{code}: {msg}")).await;
                return;
            }
        };
        let target_wt = if let Some(ref ms_id) = parent_ms_id {
            let int_handle = match core.worktrees.ensure_orchestration_worktree(
                &project.id,
                &run.id,
                &project.primary_repo_path,
                run.base_commit_sha.as_deref().unwrap_or("HEAD"),
            ) {
                Ok(h) => h,
                Err(e) => {
                    escalate_swarm_task(core, run, &mut task, &e.to_string()).await;
                    return;
                }
            };
            match core
                .worktrees
                .ensure_milestone_worktree(&int_handle, &run.id, ms_id)
            {
                Ok(h) => h.path,
                Err(e) => {
                    escalate_swarm_task(core, run, &mut task, &e.to_string()).await;
                    return;
                }
            }
        } else {
            match core.worktrees.ensure_orchestration_worktree(
                &project.id,
                &run.id,
                &project.primary_repo_path,
                run.base_commit_sha.as_deref().unwrap_or("HEAD"),
            ) {
                Ok(h) => h.path,
                Err(e) => {
                    escalate_swarm_task(core, run, &mut task, &e.to_string()).await;
                    return;
                }
            }
        };
        if let Err(err) = core.worktrees.merge_into_worktree(
            &target_wt,
            &project.primary_repo_path,
            &child_br,
            &format!("swarmoo({task_id}): integrate"),
        ) {
            escalate_swarm_task(core, run, &mut task, &format!("merge_conflict: {err}")).await;
            return;
        }
        if run_git(
            Some(&target_wt),
            &["merge-base", "--is-ancestor", &child_head, "HEAD"],
        )
        .is_err()
        {
            escalate_swarm_task(
                core,
                run,
                &mut task,
                &format!("merge_conflict: target HEAD does not contain {child_head}"),
            )
            .await;
            return;
        }
        let _ = core
            .worktrees
            .teardown(&project.primary_repo_path, &child_wt, true);
        let _ = run_git(Some(&project.primary_repo_path), &["branch", "-D", &child_br]);
        core.orchestration.swarm_task_worktrees.lock().remove(&task_id);
        core.orchestration.swarm_task_bases.lock().remove(&task_id);
    }

    task.status = TaskStatus::Done;
    task.active_run_ids.clear();
    let _ = core.store.upsert_task(task.clone()).await;
    core.emit_event(IpcEvent::TaskUpdated(task));
    release_swarm_lease(core, &task_id).await;

    // Unlock downstream Blocked -> Pending tasks whose deps are now all Done.
    let Ok(all_tasks) = core
        .store
        .list_tasks_by_orchestration(run_id, parent_ms_id.as_deref())
    else {
        return;
    };
    let done_ids: HashSet<String> = all_tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| t.id.clone())
        .collect();
    for mut cand in all_tasks.iter().cloned() {
        if cand.status == TaskStatus::Blocked
            && cand.deps.iter().all(|d| done_ids.contains(d))
        {
            cand.status = TaskStatus::Pending;
            let _ = core.store.upsert_task(cand.clone()).await;
            core.emit_event(IpcEvent::TaskUpdated(cand));
        }
    }

    if all_tasks.iter().all(|t| t.status == TaskStatus::Done) {
        if let Some(ref ms_id) = parent_ms_id {
            // Nested Teamwork Swarm milestone: hand off merged ms_wt into parent Milestone L1-L3 audit!
            crate::orchestrator::teamwork::begin_milestone_audit(core, run_id, ms_id, None).await;
            return;
        }
        let mut run_upd = run.clone();
        let now = core.now_utc_ts();
        let landing_status = if let Some(ref br) = run_upd.branch
            && is_git
        {
            core.worktrees
                .land_branch(&project.primary_repo_path, br, run_upd.config.merge_policy)
                .ok()
        } else {
            None
        };
        run_upd.status = OrchestrationRunStatus::Completed;
        run_upd.landing_status = landing_status.clone();
        run_upd.finished_at = Some(now);
        run_upd.updated_at = now;
        let _ = core.store.upsert_orchestration_run(run_upd.clone()).await;
        post_orch_inbox(
            core,
            &run_upd.project_id,
            InboxCategory::Deliverable,
            json!({
                "kind": "orchestration_deliverable",
                "run_id": run_upd.id,
                "strategy": "swarm",
                "branch": run_upd.branch,
                "landing_status": landing_status,
            }),
        )
        .await;
        if let Ok(detail) = get_run(core, &run_upd.id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
        }
    }
    core.notify_scheduler();
}

async fn escalate_swarm_task(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    task: &mut BlackboardTask,
    detail: &str,
) {
    task.status = TaskStatus::Escalated;
    task.active_run_ids.clear();
    let _ = core.store.upsert_task(task.clone()).await;
    core.emit_event(IpcEvent::TaskUpdated(task.clone()));
    release_swarm_lease(core, &task.id).await;
    let _ = post_daemon_bus_message(
        core,
        &run.id,
        SwarmBusKind::Escalation,
        format!("task {} escalated: {detail}", task.id),
        vec![],
    )
    .await;
    post_orch_inbox(
        core,
        &run.project_id,
        InboxCategory::Blocker,
        json!({
            "kind": "swarm_task_escalated",
            "run_id": run.id,
            "task_id": task.id,
            "detail": detail,
        }),
    )
    .await;
    core.notify_scheduler();
}

async fn release_swarm_lease(core: &Arc<DaemonCore>, task_id: &str) {
    core.scheduler.leases.lock().release_for_task(task_id);
    let _ = core.store.release_scope_lease(task_id).await;
}

/// 100% deterministic Daemon Stall Monitor evaluating:
/// 1. `UnansweredMention` (ignores Done/Blocked targets; queues post-turn follow-up)
/// 2. `IdleWithUnfinishedTasks` (excludes pool/lease/quota/approval/queue waits; awaits reap)
/// 3. `DeadEndDag` (zero live tasks while Blocked tasks depend on Escalated tasks)
pub async fn stall_monitor_tick(core: &Arc<DaemonCore>, now: i64) {
    let Ok(runs) = core
        .store
        .list_orchestration_runs(None, Some(OrchestrationRunStatus::Running), None)
    else {
        return;
    };
    for run in runs
        .into_iter()
        .filter(|r| r.strategy == OrchestrationStrategy::Swarm)
    {
        let Ok(tasks) = core.store.list_tasks_by_orchestration(&run.id, None) else {
            continue;
        };
        check_unanswered_mentions(core, &run, &tasks, now).await;
        check_idle_workers(core, &run, &tasks, now).await;
        check_dead_end_dag(core, &run, &tasks).await;
    }
}

async fn check_unanswered_mentions(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    tasks: &[BlackboardTask],
    now: i64,
) {
    let Ok(messages) = core.store.list_swarm_bus_messages(&run.id, None, None, None) else {
        return;
    };
    let mention_timeout = run.config.mention_timeout_secs as i64;
    let cooldown = run.config.stall_nudge_cooldown_secs as i64;
    let max_nudges = run.config.max_stall_nudges;

    for msg in messages {
        if !msg.requires_ack || now.saturating_sub(msg.created_at) < mention_timeout {
            continue;
        }
        for mention in &msg.mentions {
            let Some(target_task) = tasks.iter().find(|t| {
                t.local_task_id.as_deref() == Some(mention.as_str())
                    || t.id == *mention
                    || t.active_run_ids.iter().any(|rid| rid == mention)
            }) else {
                continue;
            };
            if matches!(target_task.status, TaskStatus::Done | TaskStatus::Blocked) {
                continue;
            }
            let acked = msg.acked_by.iter().any(|a| {
                a.actor_id == *mention
                    || a.actor_id == target_task.id
                    || target_task.local_task_id.as_deref() == Some(a.actor_id.as_str())
                    || target_task.active_run_ids.iter().any(|r| r == &a.actor_id)
            });
            if acked {
                continue;
            }

            let fp = format!("{}:unanswered_mention:{}:{}", run.id, target_task.id, msg.seq);
            let mut rec = core
                .store
                .get_swarm_stall_record(&fp)
                .ok()
                .flatten()
                .unwrap_or(SwarmStallRecord {
                    fingerprint: fp.clone(),
                    run_id: run.id.clone(),
                    stall_kind: "unanswered_mention".into(),
                    target_id: target_task.id.clone(),
                    trigger_ref: msg.seq.to_string(),
                    nudge_count: 0,
                    last_nudged_at: None,
                    escalated: false,
                });
            if rec.escalated {
                continue;
            }
            if rec
                .last_nudged_at
                .is_some_and(|t| now.saturating_sub(t) < cooldown)
            {
                continue;
            }
            if rec.nudge_count < max_nudges {
                rec.nudge_count += 1;
                rec.last_nudged_at = Some(now);
                let _ = core.store.upsert_swarm_stall_record(rec.clone()).await;
                let _ = post_daemon_bus_message(
                    core,
                    &run.id,
                    SwarmBusKind::StallAlert,
                    format!(
                        "Unanswered mention #{} for {} (nudge {}/{})",
                        msg.seq, target_task.id, rec.nudge_count, max_nudges
                    ),
                    vec![mention.clone()],
                )
                .await;
                // Queue post-turn follow-up so we NEVER double-write a live worktree.
                core.orchestration
                    .pending_mention_followups
                    .lock()
                    .entry(target_task.id.clone())
                    .or_default()
                    .push(format!("Message #{} from {}: {}", msg.seq, msg.sender_id, msg.content));
            } else {
                rec.escalated = true;
                let _ = core.store.upsert_swarm_stall_record(rec).await;
                let _ = post_daemon_bus_message(
                    core,
                    &run.id,
                    SwarmBusKind::Escalation,
                    format!(
                        "Unanswered mention #{} for {} exceeded max_stall_nudges ({max_nudges})",
                        msg.seq, target_task.id
                    ),
                    vec![mention.clone()],
                )
                .await;
                post_orch_inbox(
                    core,
                    &run.project_id,
                    InboxCategory::Blocker,
                    json!({
                        "kind": "stall_unanswered_mention",
                        "run_id": run.id,
                        "task_id": target_task.id,
                        "message_seq": msg.seq,
                    }),
                )
                .await;
            }
        }
    }
}

async fn check_idle_workers(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    tasks: &[BlackboardTask],
    now: i64,
) {
    let idle_timeout = run.config.worker_idle_timeout_secs as i64;
    let cooldown = run.config.stall_nudge_cooldown_secs as i64;
    let max_nudges = run.config.max_stall_nudges;

    for task in tasks {
        // Strictly check live worker states; Pending / Blocked / lease / pool waits are excluded.
        if !matches!(
            task.status,
            TaskStatus::InProgress | TaskStatus::Rework | TaskStatus::Reviewing
        ) || task.active_run_ids.is_empty()
        {
            continue;
        }
        for wrid in &task.active_run_ids {
            let Ok(Some(wrec)) = core.store.get_worker_run(wrid) else {
                continue;
            };
            if wrec.status != WorkerRunStatus::Running {
                continue;
            }
            let last_ts = core
                .orchestration
                .last_activity(wrid)
                .unwrap_or(wrec.started_at);
            if now.saturating_sub(last_ts) < idle_timeout {
                continue;
            }
            let fp = format!("{}:idle:{}:{wrid}", run.id, task.id);
            let mut rec = core
                .store
                .get_swarm_stall_record(&fp)
                .ok()
                .flatten()
                .unwrap_or(SwarmStallRecord {
                    fingerprint: fp.clone(),
                    run_id: run.id.clone(),
                    stall_kind: "idle_with_unfinished_tasks".into(),
                    target_id: task.id.clone(),
                    trigger_ref: wrid.clone(),
                    nudge_count: 0,
                    last_nudged_at: None,
                    escalated: false,
                });
            if rec.escalated {
                continue;
            }
            if rec
                .last_nudged_at
                .is_some_and(|t| now.saturating_sub(t) < cooldown)
            {
                continue;
            }
            if rec.nudge_count < max_nudges {
                rec.nudge_count += 1;
                rec.last_nudged_at = Some(now);
                let _ = core.store.upsert_swarm_stall_record(rec.clone()).await;
                let _ = post_daemon_bus_message(
                    core,
                    &run.id,
                    SwarmBusKind::StallAlert,
                    format!(
                        "Worker {wrid} on task {} idle for {}s (nudge {}/{})",
                        task.id,
                        now.saturating_sub(last_ts),
                        rec.nudge_count,
                        max_nudges
                    ),
                    vec![wrid.clone()],
                )
                .await;
                let _ = cancel_and_confirm_reap(core, wrid).await;
            } else {
                rec.escalated = true;
                let _ = core.store.upsert_swarm_stall_record(rec).await;
                if cancel_and_confirm_reap(core, wrid).await {
                    let mut t = task.clone();
                    escalate_swarm_task(
                        core,
                        run,
                        &mut t,
                        &format!("worker {wrid} idle exceeded max_stall_nudges ({max_nudges})"),
                    )
                    .await;
                }
            }
        }
    }
}

async fn check_dead_end_dag(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    tasks: &[BlackboardTask],
) {
    let live_count = tasks
        .iter()
        .filter(|t| {
            matches!(
                t.status,
                TaskStatus::Pending
                    | TaskStatus::InProgress
                    | TaskStatus::Ratcheting
                    | TaskStatus::Reviewing
                    | TaskStatus::Rework
                    | TaskStatus::RaceJudging
            )
        })
        .count();
    if live_count > 0 {
        return;
    }

    // Transitively find all tasks blocked on an Escalated (incl. pow_status="cancelled") task.
    let by_id: HashMap<&str, &BlackboardTask> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut poisoned: BTreeSet<String> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Escalated)
        .map(|t| t.id.clone())
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for t in tasks {
            if t.status == TaskStatus::Blocked
                && !poisoned.contains(&t.id)
                && t.deps.iter().any(|d| poisoned.contains(d))
            {
                poisoned.insert(t.id.clone());
                changed = true;
            }
        }
    }
    let blocked_dead: Vec<String> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Blocked && poisoned.contains(&t.id))
        .map(|t| t.id.clone())
        .collect();
    let escalated_ids: Vec<String> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Escalated)
        .map(|t| t.id.clone())
        .collect();
    if blocked_dead.is_empty() && escalated_ids.is_empty() {
        return;
    }
    let _ = by_id;

    let fp = format!("{}:dead_end_dag:{}:dag", run.id, run.id);
    if core
        .store
        .get_swarm_stall_record(&fp)
        .ok()
        .flatten()
        .is_some_and(|r| r.escalated)
    {
        return;
    }

    let _ = core
        .store
        .upsert_swarm_stall_record(SwarmStallRecord {
            fingerprint: fp,
            run_id: run.id.clone(),
            stall_kind: "dead_end_dag".into(),
            target_id: run.id.clone(),
            trigger_ref: "dag".into(),
            nudge_count: 0,
            last_nudged_at: Some(core.now_utc_ts()),
            escalated: true,
        })
        .await;

    let detail = format!(
        "Dead-end DAG: blocked={blocked_dead:?}, escalated_upstream={escalated_ids:?}"
    );
    let _ = post_daemon_bus_message(
        core,
        &run.id,
        SwarmBusKind::Escalation,
        detail.clone(),
        vec![],
    )
    .await;

    let mut run_upd = run.clone();
    run_upd.status = OrchestrationRunStatus::Escalated;
    run_upd.updated_at = core.now_utc_ts();
    let _ = core.store.upsert_orchestration_run(run_upd.clone()).await;
    for t in tasks {
        release_swarm_lease(core, &t.id).await;
    }
    post_orch_inbox(
        core,
        &run.project_id,
        InboxCategory::Blocker,
        json!({
            "kind": "stall_dead_end_dag",
            "run_id": run.id,
            "blocked_tasks": blocked_dead,
            "escalated_upstream": escalated_ids,
            "detail": detail,
        }),
    )
    .await;
    if let Ok(d) = get_run(core, &run.id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
    }
}
