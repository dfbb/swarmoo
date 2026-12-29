use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, EngineKind, FindingAdjudication, InboxCategory,
    IpcEvent, OrchestrationRunDetail, OrchestrationRunStatus, OrchestrationStartSpec,
    OrchestrationStrategy, Project, ReviewFinding, ReviewSeverity, StopReason, WorkerRunRecord,
    WorkerRunRole, WorkerRunStatus, ops::validate_audit_verdict,
};
use swarmoo_store::OrchestrationRunRecord;
use swarmoo_worktree::{CheckpointTrailer, run_git};
use uuid::Uuid;

use crate::core::{DaemonCore, err_store};
use crate::orchestrator::anti_tamper::{Layer1AuditReq, execute_layer1_audit};
use crate::orchestrator::auth::CallerPrincipal;
use crate::orchestrator::{
    OrchSpawnParams, build_audit_snapshot_ref, budget_stop_reason, commit_if_dirty_child,
    compute_unit_diff_digest, get_run, has_global_worker_slot, is_git_project_ready, make_run_id,
    make_synthetic_task, post_orch_inbox, spawn_orchestration_worker, validate_orch_write_allowlist,
};
use crate::ratchet::FileSnapshot;
use crate::scheduler::{EngineRouter, load_ratchet_trust_map, resolve_or_load_bundle};

pub const STANDALONE_BOOST_SCOPE: &str = "__boost__";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoostPhase {
    Exploring,
    Generating,
    VerifyingL1,
    Challenging,
    Improving,
    Verifying,
}

#[derive(Debug, Clone)]
pub struct CandidateState {
    pub label: String,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub base_commit_sha: String,
    pub author_run_id: Option<String>,
    pub author_session_id: Option<String>,
    pub author_engine: Option<EngineKind>,
    pub finished: bool,
    pub l1_passed: Option<bool>,
    pub l1_summary: Option<String>,
    pub diff_digest: Option<String>,
    pub audit_config_version: u32,
}

#[derive(Debug, Clone)]
pub struct BoostRuntimeState {
    pub milestone_scope: String,
    pub nested_milestone_id: Option<String>,
    pub phase: BoostPhase,
    pub integration_worktree: PathBuf,
    pub is_git: bool,
    pub base_commit_sha: Option<String>,
    pub pre_snapshot: Option<FileSnapshot>,
    pub author_run_ids: Vec<String>,
    pub author_session_ids: Vec<String>,
    pub last_author_run_id: Option<String>,
    pub last_author_session_id: Option<String>,
    pub last_author_engine: Option<EngineKind>,
    pub active_worker_run_id: Option<String>,
    pub active_snapshot: Option<AuditSnapshotRef>,
    pub inline_ratchets: Vec<swarmoo_core::RatchetSpec>,
    pub criteria: Vec<swarmoo_core::CompletionCriterion>,
    pub feedback_prompt: Option<String>,
    pub best_blocker_count: Option<usize>,
    pub candidates: Vec<CandidateState>,
    pub exploration_challenger_dispatched: bool,
    pub worker_attempt: u32,
}

pub async fn start_boost(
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

    if !(1..=3).contains(&spec.config.explore_candidates) {
        return Err((
            "invalid_explore_candidates".into(),
            format!(
                "explore_candidates must be in 1..=3, got {}",
                spec.config.explore_candidates
            ),
        ));
    }

    let is_git = is_git_project_ready(&project);
    if spec.config.explore_candidates > 1 && !is_git {
        return Err((
            "explore_requires_git_repo_with_head".into(),
            "explore_candidates > 1 requires a Git repository with a resolvable HEAD commit".into(),
        ));
    }

    let mut config = spec.config.clone();
    config.write_allowlist = validate_orch_write_allowlist(&config.write_allowlist)?;
    config.protected_paths = validate_orch_write_allowlist(&config.protected_paths)?;
    if config.max_rounds == 0 {
        config.max_rounds = 1;
    }
    if config.plateau_limit == 0 {
        config.plateau_limit = 1;
    }

    let run_id = make_run_id(OrchestrationStrategy::Boost);
    let now = core.now_utc_ts();

    let (integration_wt, branch, base_commit_sha, pre_snapshot) = if is_git {
        let base_head = run_git(Some(&project.primary_repo_path), &["rev-parse", "HEAD"])
            .map_err(|e| ("git_error".into(), e.to_string()))?;
        let base_sha = String::from_utf8_lossy(&base_head.stdout).trim().to_string();
        let wt = core
            .worktrees
            .ensure_orchestration_worktree(
                &project.id,
                &run_id,
                &project.primary_repo_path,
                &base_sha,
            )
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        (wt.path, Some(wt.branch), Some(base_sha), None)
    } else {
        let snap = FileSnapshot::capture(&project.primary_repo_path)
            .map_err(|e| ("io_error".into(), e.to_string()))?;
        (project.primary_repo_path.clone(), None, None, Some(snap))
    };

    let lease_task_id = format!("{run_id}:boost");
    let lease_scope = if is_git {
        format!("boost:{run_id}")
    } else {
        "repo-root".to_string()
    };
    let lease = core
        .scheduler
        .leases
        .lock()
        .try_acquire(
            &project.id,
            &lease_task_id,
            &run_id,
            &lease_scope,
            &config.write_allowlist,
            now,
        )
        .map_err(|c| ("lease_conflict".into(), c.to_string()))?;
    if let Err(err) = core.store.acquire_scope_lease(lease).await {
        core.scheduler.leases.lock().release_for_task(&lease_task_id);
        return Err(err_store(err));
    }

    let initial_phase = if config.explore_candidates > 1 {
        BoostPhase::Exploring
    } else {
        BoostPhase::Generating
    };

    let cursor_json = serde_json::json!({
        "boost_phase": phase_str(initial_phase),
        "milestone_scope": STANDALONE_BOOST_SCOPE,
        "inline_ratchets": spec.inline_ratchets,
        "criteria": spec.criteria,
    });
    let rec = OrchestrationRunRecord {
        id: run_id.clone(),
        project_id: project.id.clone(),
        strategy: OrchestrationStrategy::Boost,
        entry_alias: entry_alias.map(str::to_string),
        objective: spec.objective,
        constraints: spec.constraints,
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        paused_cursor_json: Some(cursor_json),
        pause_reason: None,
        stop_reason: None,
        audit_config_version: 1,
        config,
        branch,
        base_commit_sha: base_commit_sha.clone(),
        best_verified_commit_sha: None,
        landing_status: None,
        current_round: 1,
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

    core.orchestration.boost_runtime.lock().insert(
        run_id.clone(),
        BoostRuntimeState {
            milestone_scope: STANDALONE_BOOST_SCOPE.to_string(),
            nested_milestone_id: None,
            phase: initial_phase,
            integration_worktree: integration_wt,
            is_git,
            base_commit_sha,
            pre_snapshot,
            author_run_ids: Vec::new(),
            author_session_ids: Vec::new(),
            last_author_run_id: None,
            last_author_session_id: None,
            last_author_engine: None,
            active_worker_run_id: None,
            active_snapshot: None,
            inline_ratchets: spec.inline_ratchets,
            criteria: spec.criteria,
            feedback_prompt: None,
            best_blocker_count: None,
            candidates: Vec::new(),
            exploration_challenger_dispatched: false,
            worker_attempt: 0,
        },
    );

    let detail = get_run(core, &run_id)?;
    core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary.clone()));
    core.notify_scheduler();
    Ok(detail)
}

fn parse_boost_phase(s: &str) -> BoostPhase {
    match s {
        "exploring" => BoostPhase::Exploring,
        "generating" => BoostPhase::Generating,
        "verifying_l1" => BoostPhase::VerifyingL1,
        "challenging" => BoostPhase::Challenging,
        "improving" => BoostPhase::Improving,
        "verifying" => BoostPhase::Verifying,
        _ => BoostPhase::Improving,
    }
}

fn set_boost_phase_in_cursor(run: &mut OrchestrationRunRecord, phase: BoostPhase) {
    let mut cursor = run
        .paused_cursor_json
        .clone()
        .unwrap_or_else(|| serde_json::json!({}));
    cursor["boost_phase"] = serde_json::json!(phase_str(phase));
    run.paused_cursor_json = Some(cursor);
}

/// Ensures `BoostRuntimeState` and its `{run_id}:boost` `ScopeLease` exist in RAM, rehydrating
/// from SQLite after daemon restart or `StoppedByLimit -> Resume`.
pub(crate) async fn ensure_boost_runtime(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    now: i64,
) -> Option<BoostRuntimeState> {
    let is_git = is_git_project_ready(project);
    let lease_task = format!("{}:boost", run.id);
    let has_lease = core
        .scheduler
        .leases
        .lock()
        .list_for_project(&project.id)
        .iter()
        .any(|l| l.task_id == lease_task);
    if !has_lease {
        let lease_scope = if is_git {
            format!("boost:{}", run.id)
        } else {
            "repo-root".to_string()
        };
        let Ok(lease) = core.scheduler.leases.lock().try_acquire(
            &project.id,
            &lease_task,
            &run.id,
            &lease_scope,
            &run.config.write_allowlist,
            now,
        ) else {
            return None;
        };
        if core.store.acquire_scope_lease(lease).await.is_err() {
            core.scheduler.leases.lock().release_for_task(&lease_task);
            return None;
        }
    }

    if let Some(existing) = core.orchestration.boost_runtime.lock().get(&run.id).cloned() {
        return Some(existing);
    }

    let integration_wt = if is_git {
        let base = run.base_commit_sha.as_deref().unwrap_or("HEAD");
        core.worktrees
            .ensure_orchestration_worktree(&project.id, &run.id, &project.primary_repo_path, base)
            .ok()
            .map(|w| w.path)?
    } else {
        project.primary_repo_path.clone()
    };
    let pre_snapshot = if is_git {
        None
    } else {
        FileSnapshot::capture(&project.primary_repo_path).ok()
    };
    let cursor = run.paused_cursor_json.as_ref();
    let saved_phase = cursor
        .and_then(|c| c.get("boost_phase"))
        .and_then(|v| v.as_str())
        .map(parse_boost_phase)
        .unwrap_or(if run.current_round <= 1 {
            BoostPhase::Generating
        } else {
            BoostPhase::Improving
        });
    let phase = match saved_phase {
        BoostPhase::VerifyingL1 | BoostPhase::Verifying => BoostPhase::Improving,
        other => other,
    };
    let inline_ratchets: Vec<swarmoo_core::RatchetSpec> = cursor
        .and_then(|c| c.get("inline_ratchets"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let criteria: Vec<swarmoo_core::CompletionCriterion> = cursor
        .and_then(|c| c.get("criteria"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    let workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(&run.id), None, None)
        .unwrap_or_default();
    let mut author_run_ids = Vec::new();
    let mut author_session_ids = Vec::new();
    let mut last_author_run_id = None;
    let mut last_author_session_id = None;
    let mut last_author_engine = None;
    for w in &workers {
        if !w.read_only {
            author_run_ids.push(w.id.clone());
            if let Some(ref sid) = w.cli_session_id
                && !author_session_ids.contains(sid)
            {
                author_session_ids.push(sid.clone());
            }
            last_author_run_id = Some(w.id.clone());
            last_author_session_id = w.cli_session_id.clone();
            last_author_engine = Some(w.engine);
        }
    }
    let active_snapshot = core
        .store
        .list_audit_verdicts(&run.id, Some(STANDALONE_BOOST_SCOPE), false)
        .ok()
        .and_then(|vs| {
            vs.into_iter()
                .find(|v| {
                    v.audit_attempt == run.current_round
                        && v.layer == AuditLayer::DeterministicRatchet
                        && v.approved
                })
                .map(|v| v.snapshot)
        });
    let rehydrated_phase = if phase == BoostPhase::Challenging && active_snapshot.is_none() {
        BoostPhase::Improving
    } else {
        phase
    };
    let rt = BoostRuntimeState {
        milestone_scope: STANDALONE_BOOST_SCOPE.to_string(),
        nested_milestone_id: None,
        phase: rehydrated_phase,
        integration_worktree: integration_wt,
        is_git,
        base_commit_sha: run.base_commit_sha.clone(),
        pre_snapshot,
        author_run_ids,
        author_session_ids,
        last_author_run_id,
        last_author_session_id,
        last_author_engine,
        active_worker_run_id: None,
        active_snapshot,
        inline_ratchets,
        criteria,
        feedback_prompt: cursor
            .and_then(|c| c.get("steering_note"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        best_blocker_count: None,
        candidates: Vec::new(),
        exploration_challenger_dispatched: false,
        worker_attempt: workers.len() as u32,
    };
    core.orchestration
        .boost_runtime
        .lock()
        .insert(run.id.clone(), rt.clone());
    Some(rt)
}

pub async fn dispatch_boost_runs(core: &Arc<DaemonCore>, now: i64) {
    let Ok(runs) = core
        .store
        .list_orchestration_runs(None, Some(OrchestrationRunStatus::Running), None)
    else {
        return;
    };
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    if candidates.is_empty() {
        return;
    }

    for run in runs
        .into_iter()
        .filter(|r| r.strategy == OrchestrationStrategy::Boost)
    {
        if !has_global_worker_slot(core) {
            break;
        }
        let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
            continue;
        };
        let Some(rt) = ensure_boost_runtime(core, &run, &project, now).await else {
            continue;
        };
        if rt.active_worker_run_id.is_some() {
            continue;
        }
        dispatch_boost_step(core, &run, &project, &run.id, &rt, &candidates, now).await;
    }
}

/// Drives one step of a nested `MilestoneExecutionMode::Boost` milestone inside a Teamwork run,
/// targeting `ms_wt` and handing off to the parent Milestone's L1-L3 audit gate once Challenger approves.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_nested_boost_milestone(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    ms: &swarmoo_core::MilestoneRecord,
    ms_wt: &std::path::Path,
    extra_ratchets: &[swarmoo_core::RatchetSpec],
    candidates: &[EngineKind],
    now: i64,
) {
    if !has_global_worker_slot(core) {
        return;
    }
    if core
        .orchestration
        .auditing_in_flight
        .lock()
        .contains(&format!("{}:{}", run.id, ms.id))
    {
        return;
    }
    let rt_key = format!("{}:ms:{}", run.id, ms.id);
    let rt = {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(existing) = g.get(&rt_key) {
            existing.clone()
        } else {
            let is_git = is_git_project_ready(project);
            let pre_snapshot = if is_git {
                None
            } else {
                core.orchestration
                    .pre_snapshots
                    .lock()
                    .get(&format!("ms:{}:{}", run.id, ms.id))
                    .cloned()
                    .or_else(|| FileSnapshot::capture(ms_wt).ok())
            };
            let parent_feedback = if ms.audit_attempts > 0 {
                let verdicts = core
                    .store
                    .list_audit_verdicts(&run.id, Some(&ms.id), false)
                    .unwrap_or_default();
                let mut lines = Vec::new();
                for v in verdicts.iter().filter(|v| {
                    v.audit_attempt == ms.audit_attempts && v.layer != AuditLayer::Challenge
                }) {
                    if v.layer == AuditLayer::DeterministicRatchet && !v.approved {
                        lines.push(format!("- [L1 Deterministic] {}", v.summary));
                    }
                    for f in &v.findings {
                        if f.severity == ReviewSeverity::Blocker
                            && f.adjudication != Some(FindingAdjudication::Drop)
                        {
                            lines.push(format!(
                                "- [{:?} BLOCKER] {}:{} — {}",
                                v.layer,
                                f.file.as_deref().unwrap_or("?"),
                                f.line.unwrap_or(0),
                                f.rationale
                            ));
                        }
                    }
                }
                if lines.is_empty() {
                    None
                } else {
                    Some(lines.join("\n"))
                }
            } else {
                None
            };
            let fresh = BoostRuntimeState {
                milestone_scope: format!("{}:boost", ms.id),
                nested_milestone_id: Some(ms.id.clone()),
                phase: BoostPhase::Generating,
                integration_worktree: ms_wt.to_path_buf(),
                is_git,
                base_commit_sha: ms.audit_base_commit_sha.clone(),
                pre_snapshot,
                author_run_ids: Vec::new(),
                author_session_ids: Vec::new(),
                last_author_run_id: None,
                last_author_session_id: None,
                last_author_engine: None,
                active_worker_run_id: None,
                active_snapshot: None,
                inline_ratchets: extra_ratchets.to_vec(),
                criteria: ms.criteria.clone(),
                feedback_prompt: parent_feedback,
                best_blocker_count: None,
                candidates: Vec::new(),
                exploration_challenger_dispatched: false,
                worker_attempt: 0,
            };
            g.insert(rt_key.clone(), fresh.clone());
            fresh
        }
    };
    if rt.active_worker_run_id.is_some() {
        return;
    }
    dispatch_boost_step(core, run, project, &rt_key, &rt, candidates, now).await;
}

async fn dispatch_boost_step(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    rt_key: &str,
    rt: &BoostRuntimeState,
    candidates: &[EngineKind],
    now: i64,
) {
    let tiering = core.effective_project_tiering(project);
    let current_round = if rt.nested_milestone_id.is_some() {
        rt.worker_attempt.max(1)
    } else {
        run.current_round.max(1)
    };

    match rt.phase {
        BoostPhase::Exploring => {
            if rt.candidates.is_empty() {
                let _ = launch_exploration_candidates(core, run, project, rt, candidates, now).await;
            }
        }
        BoostPhase::Generating | BoostPhase::Improving => {
            let is_improve = rt.phase == BoostPhase::Improving;
            let (engine, model, effort) = if is_improve
                && let Some(prev_eng) = rt.last_author_engine
                && candidates.contains(&prev_eng)
            {
                let (m, e) = crate::scheduler::resolve_model_and_effort_pub(
                    &tiering,
                    swarmoo_core::ModelSlot::Coder,
                    prev_eng,
                );
                (prev_eng, m, e)
            } else if let Some(sel) = EngineRouter::select_implementer(candidates, &tiering) {
                sel
            } else {
                return;
            };

            let resume_sid = if is_improve && rt.last_author_engine == Some(engine) {
                rt.last_author_session_id.clone()
            } else {
                None
            };
            let nested_ms = rt
                .nested_milestone_id
                .as_deref()
                .and_then(|ms_id| core.store.get_orchestration_milestone(&run.id, ms_id).ok().flatten());
            let effective_allowlist = nested_ms
                .as_ref()
                .filter(|m| !m.write_allowlist.is_empty())
                .map(|m| m.write_allowlist.clone())
                .unwrap_or_else(|| run.config.write_allowlist.clone());
            let ms_context = nested_ms
                .as_ref()
                .map(|m| {
                    format!(
                        "\n\nMilestone '{}' ({}):\n{}\nWrite allowlist: {:?}\nCriteria: {:?}",
                        m.id, m.title, m.description, m.write_allowlist, m.criteria
                    )
                })
                .unwrap_or_default();
            let worker_run_id = format!("run-{}", Uuid::new_v4().simple());
            let attempt = rt.worker_attempt + 1;
            let prompt_round = if rt.nested_milestone_id.is_some() {
                attempt
            } else {
                current_round
            };
            let prompt = if is_improve {
                format!(
                    "Boost round {} improvement for: {}{}\n\nAddress every finding/failure below inside this worktree:\n{}",
                    prompt_round,
                    run.objective,
                    ms_context,
                    rt.feedback_prompt.clone().unwrap_or_default()
                )
            } else {
                let rework_block = rt
                    .feedback_prompt
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|fb| format!("\n\nActive Parent Audit Blockers to Resolve:\n{fb}"))
                    .unwrap_or_default();
                format!(
                    "Boost objective (round 1): {}{}\n\nConstraints:\n{}{}",
                    run.objective,
                    ms_context,
                    run.constraints.join("\n- "),
                    rework_block
                )
            };
            let task = make_synthetic_task(
                &project.id,
                &format!("{}:boost", rt_key),
                &run.objective,
                &prompt,
                &format!("boost:{}", rt_key),
                effective_allowlist,
                rt.inline_ratchets.clone(),
                &run.id,
                rt.nested_milestone_id.clone(),
            );
            {
                let mut g = core.orchestration.boost_runtime.lock();
                if let Some(st) = g.get_mut(rt_key) {
                    st.active_worker_run_id = Some(worker_run_id.clone());
                    st.worker_attempt = attempt;
                    st.author_run_ids.push(worker_run_id.clone());
                    st.last_author_run_id = Some(worker_run_id.clone());
                    st.last_author_engine = Some(engine);
                }
            }
            let run_id_cb = run.id.clone();
            let rt_key_cb = rt_key.to_string();
            let res = spawn_orchestration_worker(
                core,
                OrchSpawnParams {
                    run_id: worker_run_id.clone(),
                    orchestration_run_id: run.id.clone(),
                    milestone_id: rt.nested_milestone_id.clone(),
                    milestone_scope: Some(rt.milestone_scope.clone()),
                    audit_attempt: Some(attempt),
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
                    worktree_path: rt.integration_worktree.clone(),
                    branch: run.branch.clone(),
                    extra_read_dirs: vec![],
                    resume_session_id: resume_sid,
                    parent_run_id: rt.last_author_run_id.clone(),
                    attempt,
                    prompt,
                    timeout: None,
                    now,
                },
                move |c, worker, _outcome, _elapsed| async move {
                    on_boost_author_finished(&c, &run_id_cb, &rt_key_cb, worker).await;
                },
            )
            .await;
            if res.is_err() {
                let mut g = core.orchestration.boost_runtime.lock();
                if let Some(st) = g.get_mut(rt_key)
                    && st.active_worker_run_id.as_deref() == Some(worker_run_id.as_str())
                {
                    st.active_worker_run_id = None;
                }
            }
        }
        BoostPhase::Challenging => {
            if !rt.candidates.is_empty() && rt.exploration_challenger_dispatched {
                return;
            }
            let _ = spawn_boost_challenger(core, run, project, rt_key, rt, candidates, now).await;
        }
        BoostPhase::VerifyingL1 | BoostPhase::Verifying => {}
    }
}

async fn launch_exploration_candidates(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    rt: &BoostRuntimeState,
    candidates: &[EngineKind],
    now: i64,
) -> Result<(), (String, String)> {
    let base_sha = rt
        .base_commit_sha
        .clone()
        .ok_or_else(|| ("explore_requires_git_repo_with_head".into(), "missing base sha".into()))?;
    let int_handle = core
        .worktrees
        .ensure_orchestration_worktree(&project.id, &run.id, &project.primary_repo_path, &base_sha)
        .map_err(|e| ("worktree_error".into(), e.to_string()))?;

    let k = run.config.explore_candidates as usize;
    let mut cand_states = Vec::with_capacity(k);
    for idx in 1..=k {
        let label = format!("cand-{idx}");
        let slug = format!("orch-{}-{label}", run.id);
        let branch = format!("swarmoo/orch/{}-{label}", run.id);
        let wt = core
            .worktrees
            .create_child_worktree(&int_handle, &slug, &branch)
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        cand_states.push(CandidateState {
            label,
            branch,
            worktree_path: wt.path,
            base_commit_sha: base_sha.clone(),
            author_run_id: None,
            author_session_id: None,
            author_engine: None,
            finished: false,
            l1_passed: None,
            l1_summary: None,
            diff_digest: None,
            audit_config_version: run.audit_config_version,
        });
    }

    {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(&run.id) {
            st.candidates = cand_states.clone();
            st.active_worker_run_id = Some(format!("explore:{}", run.id));
        }
    }

    let tiering = core.effective_project_tiering(project);
    for (i, cand) in cand_states.iter().enumerate() {
        let engine = candidates[i % candidates.len()];
        let (model, effort) = crate::scheduler::resolve_model_and_effort_pub(
            &tiering,
            swarmoo_core::ModelSlot::Coder,
            engine,
        );
        let worker_run_id = format!("run-{}", Uuid::new_v4().simple());
        let label = cand.label.clone();
        let prompt = format!(
            "Exploration candidate {label} (approach #{}) for objective:\n{}\n\nConstraints:\n{}",
            i + 1,
            run.objective,
            run.constraints.join("\n- ")
        );
        let task = make_synthetic_task(
            &project.id,
            &format!("{}:boost:{label}", run.id),
            &run.objective,
            &prompt,
            &format!("boost:{}:{label}", run.id),
            run.config.write_allowlist.clone(),
            rt.inline_ratchets.clone(),
            &run.id,
            None,
        );
        {
            let mut g = core.orchestration.boost_runtime.lock();
            if let Some(st) = g.get_mut(&run.id) {
                st.author_run_ids.push(worker_run_id.clone());
                if let Some(cs) = st.candidates.iter_mut().find(|c| c.label == label) {
                    cs.author_run_id = Some(worker_run_id.clone());
                    cs.author_engine = Some(engine);
                }
            }
        }
        let run_id_cb = run.id.clone();
        let label_cb = label.clone();
        let _ = spawn_orchestration_worker(
            core,
            OrchSpawnParams {
                run_id: worker_run_id,
                orchestration_run_id: run.id.clone(),
                milestone_id: None,
                milestone_scope: Some(rt.milestone_scope.clone()),
                audit_attempt: Some(1),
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
                worktree_path: cand.worktree_path.clone(),
                branch: Some(cand.branch.clone()),
                extra_read_dirs: vec![],
                resume_session_id: None,
                parent_run_id: None,
                attempt: 1,
                prompt,
                timeout: None,
                now,
            },
            move |c, worker, _out, _el| async move {
                on_exploration_candidate_finished(&c, &run_id_cb, &label_cb, worker).await;
            },
        )
        .await;
    }

    Ok(())
}

async fn on_exploration_candidate_finished(
    core: &Arc<DaemonCore>,
    run_id: &str,
    label: &str,
    worker: WorkerRunRecord,
) {
    if worker.status == WorkerRunStatus::Cancelled {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(run_id)
            && st.active_worker_run_id.as_deref() == Some(worker.id.as_str())
        {
            st.active_worker_run_id = None;
        }
        return;
    }
    let Ok(Some(run)) = core.store.get_orchestration_run(run_id) else {
        return;
    };
    if run.status.is_terminal() || run.status == OrchestrationRunStatus::Paused {
        return;
    }
    let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
        return;
    };
    let rt_opt = core.orchestration.boost_runtime.lock().get(run_id).cloned();
    let Some(rt) = rt_opt else { return };
    let Some(cand) = rt.candidates.iter().find(|c| c.label == label).cloned() else {
        return;
    };

    let task = make_synthetic_task(
        &project.id,
        &format!("{run_id}:boost:{label}"),
        &run.objective,
        "",
        &format!("boost:{run_id}:{label}"),
        run.config.write_allowlist.clone(),
        rt.inline_ratchets.clone(),
        run_id,
        None,
    );
    let l1_res = if let Ok(bundle) = resolve_or_load_bundle(
        core,
        &project,
        &task,
        WorkerRunRole::Implementer,
        swarmoo_core::BotRole::Worker,
    ) {
        let trust = load_ratchet_trust_map(core);
        Some(
            execute_layer1_audit(
                &core.ratchet_executor,
                &Layer1AuditReq {
                    bundle: &bundle,
                    extra_ratchets: &[],
                    worktree_path: &cand.worktree_path,
                    primary_repo: &project.primary_repo_path,
                    audit_base_commit_sha: Some(&cand.base_commit_sha),
                    write_allowlist: &run.config.write_allowlist,
                    protected_paths: &run.config.protected_paths,
                    allow_test_modification: run.config.allow_test_modification,
                    pre_snapshot: None,
                    trust_map: &trust,
                    criteria: &rt.criteria,
                    store: Some(core.store()),
                    project_id: Some(&project.id),
                },
            )
            .await,
        )
    } else {
        None
    };

    let digest = compute_unit_diff_digest(&cand.worktree_path, Some(&cand.base_commit_sha), None);
    let (l1_passed, l1_summary) = match l1_res {
        Some(outcome) => (
            outcome.passed,
            outcome
                .results
                .iter()
                .map(|r| format!("{}: exit={} {}", r.ratchet_id, r.exit_code, r.summary))
                .collect::<Vec<_>>()
                .join(" | "),
        ),
        None => (false, "failed to resolve capability bundle for L1".into()),
    };

    let all_done = {
        let mut g = core.orchestration.boost_runtime.lock();
        let Some(st) = g.get_mut(run_id) else {
            return;
        };
        if let Some(sid) = worker.cli_session_id.clone()
            && !st.author_session_ids.contains(&sid)
        {
            st.author_session_ids.push(sid);
        }
        if let Some(cs) = st.candidates.iter_mut().find(|c| c.label == label) {
            cs.finished = true;
            cs.author_session_id = worker.cli_session_id;
            cs.l1_passed = Some(l1_passed);
            cs.l1_summary = Some(l1_summary);
            cs.diff_digest = Some(digest);
            cs.audit_config_version = run.audit_config_version;
        }
        let done = st.candidates.iter().all(|c| c.finished);
        if done {
            st.phase = BoostPhase::Challenging;
            st.active_worker_run_id = None;
        }
        done
    };

    if all_done {
        let mut r = run;
        set_boost_phase_in_cursor(&mut r, BoostPhase::Challenging);
        let _ = core.store.upsert_orchestration_run(r).await;
        core.notify_scheduler();
    }
}

async fn on_boost_author_finished(
    core: &Arc<DaemonCore>,
    run_id: &str,
    rt_key: &str,
    worker: WorkerRunRecord,
) {
    if worker.status == WorkerRunStatus::Cancelled {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(rt_key)
            && st.active_worker_run_id.as_deref() == Some(worker.id.as_str())
        {
            st.active_worker_run_id = None;
        }
        return;
    }
    let Ok(mut run) = core
        .store
        .get_orchestration_run(run_id)
        .map(|opt| opt.ok_or(()))
        .unwrap_or(Err(()))
    else {
        return;
    };
    if run.status.is_terminal() || run.status == OrchestrationRunStatus::Paused {
        return;
    }
    let Ok(Some(project)) = core.store.get_project(&run.project_id) else {
        return;
    };
    let (milestone_scope, nested_ms_id, is_git, base_sha, int_wt, pre_snap, inline_ratchets, criteria, round_num) = {
        let mut g = core.orchestration.boost_runtime.lock();
        let Some(st) = g.get_mut(rt_key) else {
            return;
        };
        if let Some(ref sid) = worker.cli_session_id {
            st.last_author_session_id = Some(sid.clone());
            if !st.author_session_ids.contains(sid) {
                st.author_session_ids.push(sid.clone());
            }
        }
        if st.active_worker_run_id.as_deref() == Some(worker.id.as_str()) {
            st.active_worker_run_id = None;
        }
        let round_num = if st.nested_milestone_id.is_some() {
            st.worker_attempt.max(1)
        } else {
            run.current_round.max(1)
        };
        st.phase = if round_num == 1 {
            BoostPhase::VerifyingL1
        } else {
            BoostPhase::Verifying
        };
        (
            st.milestone_scope.clone(),
            st.nested_milestone_id.clone(),
            st.is_git,
            st.base_commit_sha.clone(),
            st.integration_worktree.clone(),
            st.pre_snapshot.clone(),
            st.inline_ratchets.clone(),
            st.criteria.clone(),
            round_num,
        )
    };

    let effective_allowlist = nested_ms_id
        .as_deref()
        .and_then(|ms_id| core.store.get_orchestration_milestone(&run.id, ms_id).ok().flatten())
        .filter(|m| !m.write_allowlist.is_empty())
        .map(|m| m.write_allowlist)
        .unwrap_or_else(|| run.config.write_allowlist.clone());
    // Run Layer 1 deterministically (fast-fail BEFORE spending tokens on Challenger).
    let task = make_synthetic_task(
        &project.id,
        &format!("{run_id}:boost"),
        &run.objective,
        "",
        &format!("boost:{run_id}"),
        effective_allowlist.clone(),
        inline_ratchets,
        run_id,
        None,
    );
    let bundle = match resolve_or_load_bundle(
        core,
        &project,
        &task,
        WorkerRunRole::Implementer,
        swarmoo_core::BotRole::Worker,
    ) {
        Ok(b) => b,
        Err((code, msg)) => {
            halt_boost(
                core,
                &mut run,
                &project,
                rt_key,
                StopReason::MaxRoundsReached,
                &format!("{code}: {msg}"),
            )
            .await;
            return;
        }
    };
    let trust = load_ratchet_trust_map(core);
    let l1 = execute_layer1_audit(
        &core.ratchet_executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets: &[],
            worktree_path: &int_wt,
            primary_repo: &project.primary_repo_path,
            audit_base_commit_sha: base_sha.as_deref(),
            write_allowlist: &effective_allowlist,
            protected_paths: &run.config.protected_paths,
            allow_test_modification: run.config.allow_test_modification,
            pre_snapshot: if is_git { None } else { pre_snap.as_ref() },
            trust_map: &trust,
            criteria: &criteria,
            store: Some(core.store()),
            project_id: Some(&project.id),
        },
    )
    .await;

    let snapshot = build_audit_snapshot_ref(
        &int_wt,
        base_sha.as_deref(),
        if is_git { None } else { pre_snap.as_ref() },
        run.audit_config_version,
    );
    let cur_digest = snapshot.audited_diff_digest.clone();
    let now = core.now_utc_ts();

    if run.current_round > 1 && run.last_diff_digest.as_deref() == Some(cur_digest.as_str()) {
        run.consecutive_plateau_rounds = run.consecutive_plateau_rounds.saturating_add(1);
    } else {
        run.consecutive_plateau_rounds = 0;
    }
    run.last_diff_digest = Some(cur_digest.clone());
    run.updated_at = now;

    let l1_summary = if l1.passed {
        "Layer 1 passed".to_string()
    } else {
        l1.results
            .iter()
            .filter(|r| r.exit_code != 0 || r.timed_out)
            .map(|r| format!("{}: {}", r.ratchet_id, r.summary))
            .collect::<Vec<_>>()
            .join("; ")
    };

    let l1_verdict = AuditVerdict {
        id: format!("av-{}-{milestone_scope}-r{round_num}-l1", run.id),
        run_id: run.id.clone(),
        milestone_scope: milestone_scope.clone(),
        audit_attempt: round_num,
        layer: AuditLayer::DeterministicRatchet,
        snapshot: snapshot.clone(),
        superseded: false,
        auditor_run_id: None,
        auditor_engine: None,
        approved: l1.passed,
        winner_candidate: None,
        summary: l1_summary.clone(),
        findings: vec![],
        evidence_json: serde_json::json!({
            "changed_paths": l1.changed_paths,
            "ratchet_results": l1.results,
            "criterion_results": l1.criterion_results,
            "test_modification_flag": l1.test_modification_flag,
        }),
        created_at: now,
    };
    let _ = core.store.upsert_audit_verdict(l1_verdict).await;
    core.emit_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: run.id.clone(),
        milestone_scope: milestone_scope.clone(),
        layer: AuditLayer::DeterministicRatchet,
        attempt: round_num,
        approved: l1.passed,
    });

    if !l1.passed {
        // FAST-FAIL: zero Challenger spawns when L1 fails!
        if nested_ms_id.is_none() && run.consecutive_plateau_rounds >= run.config.plateau_limit {
            halt_boost(core, &mut run, &project, rt_key, StopReason::PlateauDetected, &l1_summary).await;
            return;
        }
        if let Some(reason) = budget_stop_reason(
            &run.config,
            run.total_input_tokens,
            run.total_output_tokens,
            run.created_at,
            now,
        ) {
            halt_boost(core, &mut run, &project, rt_key, reason, &l1_summary).await;
            return;
        }
        if round_num >= run.config.max_rounds {
            halt_boost(core, &mut run, &project, rt_key, StopReason::MaxRoundsReached, &l1_summary).await;
            return;
        }
        if nested_ms_id.is_none() {
            run.current_round = run.current_round.saturating_add(1);
            set_boost_phase_in_cursor(&mut run, BoostPhase::Improving);
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
        }
        {
            let mut g = core.orchestration.boost_runtime.lock();
            if let Some(st) = g.get_mut(rt_key) {
                st.phase = BoostPhase::Improving;
                st.feedback_prompt = Some(format!("Layer 1 failed:\n{l1_summary}"));
                st.active_snapshot = None;
            }
        }
        if let Ok(detail) = get_run(core, run_id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
        }
        core.notify_scheduler();
        return;
    }

    // L1 passed: check plateau before spawning Challenger.
    if nested_ms_id.is_none() && run.current_round > 1 && run.consecutive_plateau_rounds >= run.config.plateau_limit {
        checkpoint_best_if_git(core, &mut run, &project, &int_wt, &cur_digest).await;
        halt_boost(core, &mut run, &project, rt_key, StopReason::PlateauDetected, "diff_digest plateau reached")
            .await;
        return;
    }

    if nested_ms_id.is_none() {
        set_boost_phase_in_cursor(&mut run, BoostPhase::Challenging);
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
    }
    {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(rt_key) {
            st.phase = BoostPhase::Challenging;
            st.active_snapshot = Some(snapshot);
        }
    }
    if let Ok(detail) = get_run(core, run_id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
    }
    core.notify_scheduler();
}

async fn spawn_boost_challenger(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    rt_key: &str,
    rt: &BoostRuntimeState,
    candidates: &[EngineKind],
    now: i64,
) -> Result<(), (String, String)> {
    let tiering = core.effective_project_tiering(project);
    let impl_eng = rt.last_author_engine.unwrap_or(candidates[0]);
    let Some((engine, model, effort, warning)) =
        EngineRouter::select_reviewer(candidates, impl_eng, &tiering)
    else {
        return Ok(());
    };
    let round_num = if rt.nested_milestone_id.is_some() {
        rt.worker_attempt.max(1)
    } else {
        run.current_round.max(1)
    };
    let worker_run_id = format!("run-{}", Uuid::new_v4().simple());
    let extra_read_dirs: Vec<PathBuf> = rt
        .candidates
        .iter()
        .map(|c| c.worktree_path.clone())
        .collect();
    let is_exploration = !rt.candidates.is_empty();
    let prompt = if is_exploration {
        let mut lines = vec![format!(
            "Exploration judging for Boost run {} ({}): pick winner_candidate from:",
            run.id, run.objective
        )];
        for c in &rt.candidates {
            lines.push(format!(
                "- {}: l1_passed={:?}, worktree={}, summary={}",
                c.label,
                c.l1_passed,
                c.worktree_path.display(),
                c.l1_summary.as_deref().unwrap_or("")
            ));
        }
        lines.push("Call orchestration_audit_submit with layer=challenge and winner_candidate.".into());
        lines.join("\n")
    } else {
        let nested_context = rt
            .nested_milestone_id
            .as_deref()
            .and_then(|ms_id| core.store.get_orchestration_milestone(&run.id, ms_id).ok().flatten())
            .map(|m| {
                format!(
                    "\nMilestone '{}' ({}):\n{}\nWrite allowlist: {:?}",
                    m.id, m.title, m.description, m.write_allowlist
                )
            })
            .unwrap_or_default();
        let guidance = if round_num > 1 {
            "Follow-up verification round: verify prior round BLOCKERs are resolved without regressions. Approve once prior blockers are fixed and the stated specification is met (put minor hardening or exotic syntax/fuzz edge cases under NIT rather than blocking)."
        } else {
            "Evaluate against the stated specification and constraints; flag only material spec violations or concrete bugs as BLOCKER (put minor hardening or exotic edge cases under NIT), and approve if the specification is met."
        };
        format!(
            "Challenge Boost run {} round {} ({}). Layer 1 passed.{}\nConstraints: {:?}\n{}\nSubmit via orchestration_audit_submit (milestone_scope='{}', layer='challenge').",
            run.id,
            round_num,
            run.objective,
            nested_context,
            run.constraints,
            guidance,
            rt.milestone_scope
        )
    };
    let task = make_synthetic_task(
        &project.id,
        &format!("{}:challenge", rt_key),
        &run.objective,
        &prompt,
        &format!("boost:{}:challenge", rt_key),
        vec![],
        vec![],
        &run.id,
        rt.nested_milestone_id.clone(),
    );
    {
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(rt_key) {
            st.active_worker_run_id = Some(worker_run_id.clone());
            if is_exploration {
                st.exploration_challenger_dispatched = true;
            }
        }
    }
    let rt_key_cb = rt_key.to_string();
    spawn_orchestration_worker(
        core,
        OrchSpawnParams {
            run_id: worker_run_id,
            orchestration_run_id: run.id.clone(),
            milestone_id: rt.nested_milestone_id.clone(),
            milestone_scope: Some(rt.milestone_scope.clone()),
            audit_attempt: Some(round_num),
            audit_layer: Some(AuditLayer::Challenge),
            generation: Some(run.current_generation),
            handoff_id: None,
            project: project.clone(),
            task,
            role: WorkerRunRole::Challenger,
            read_only: true,
            engine,
            model,
            effort,
            fallback_warning: warning,
            worktree_path: rt.integration_worktree.clone(),
            branch: run.branch.clone(),
            extra_read_dirs,
            resume_session_id: None,
            parent_run_id: None,
            attempt: round_num,
            prompt,
            timeout: None,
            now,
        },
        move |c, worker, _out, _el| async move {
            let mut cleared = false;
            {
                let mut g = c.orchestration.boost_runtime.lock();
                if let Some(st) = g.get_mut(&rt_key_cb)
                    && st.active_worker_run_id.as_deref() == Some(worker.id.as_str())
                {
                    st.active_worker_run_id = None;
                    cleared = true;
                }
            }
            if cleared {
                c.notify_scheduler();
            }
        },
    )
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn submit_challenge_verdict(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    milestone_scope: &str,
    approved: bool,
    summary: String,
    mut findings: Vec<ReviewFinding>,
    winner_candidate: Option<String>,
) -> Result<AuditVerdict, (String, String)> {
    let CallerPrincipal::Worker(binding) = principal else {
        return Err((
            "untrusted_audit_origin".into(),
            "Challenge verdict requires an assigned Challenger worker token".into(),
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
    let rt_key = if run.strategy == OrchestrationStrategy::Teamwork {
        let ms_id = milestone_scope
            .strip_suffix(":boost")
            .unwrap_or(milestone_scope);
        format!("{run_id}:ms:{ms_id}")
    } else {
        run_id.to_string()
    };
    let existing_rt = core.orchestration.boost_runtime.lock().get(&rt_key).cloned();
    let rt = match existing_rt {
        Some(rt) => rt,
        None if run.strategy == OrchestrationStrategy::Boost => {
            ensure_boost_runtime(core, &run, &project, core.now_utc_ts())
                .await
                .ok_or_else(|| {
                    ("invalid_state_transition".into(), "boost runtime not active".into())
                })?
        }
        None => {
            return Err((
                "invalid_state_transition".into(),
                "boost runtime not active".into(),
            ));
        }
    };

    if milestone_scope != rt.milestone_scope {
        return Err((
            "untrusted_audit_origin".into(),
            format!("unexpected milestone_scope '{milestone_scope}'"),
        ));
    }
    let expected_round = if rt.nested_milestone_id.is_some() {
        rt.worker_attempt.max(1)
    } else {
        run.current_round.max(1)
    };
    if rt.phase != BoostPhase::Challenging {
        return Err((
            "untrusted_audit_origin".into(),
            format!("challenge verdict rejected outside Challenging phase ({:?})", rt.phase),
        ));
    }
    if binding.audit_attempt != Some(expected_round) {
        return Err((
            "untrusted_audit_origin".into(),
            format!(
                "stale challenger token round {:?} does not match active round {expected_round}",
                binding.audit_attempt
            ),
        ));
    }
    if let Some(ref active_wid) = rt.active_worker_run_id
        && active_wid != &binding.worker_run_id
    {
        return Err((
            "untrusted_audit_origin".into(),
            format!(
                "challenger worker '{}' does not match active challenger '{active_wid}'",
                binding.worker_run_id
            ),
        ));
    }
    if rt.author_run_ids.contains(&binding.worker_run_id) {
        return Err((
            "untrusted_audit_origin".into(),
            "author worker cannot audit its own worktree".into(),
        ));
    }
    let auditor_run = core
        .store
        .get_worker_run(&binding.worker_run_id)
        .map_err(err_store)?;
    if let Some(ref wrec) = auditor_run
        && let Some(ref sid) = wrec.cli_session_id
        && rt.author_session_ids.contains(sid)
    {
        return Err((
            "untrusted_audit_origin".into(),
            "auditor session matches an author session".into(),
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
    let active_blockers = findings
        .iter()
        .filter(|f| {
            f.severity == ReviewSeverity::Blocker
                && f.adjudication != Some(FindingAdjudication::Drop)
        })
        .count();

    let now = core.now_utc_ts();

    // Exploration judging branch: re-verify winner snapshot, promote onto integration branch,
    // verify merge integrity before teardown/checkpoint, and tear down losers.
    if !rt.candidates.is_empty() {
        let Some(winner_label) = winner_candidate.clone() else {
            return Err((
                "invalid_input".into(),
                "exploration Challenge verdict must specify winner_candidate".into(),
            ));
        };
        let Some(winner) = rt.candidates.iter().find(|c| c.label == winner_label).cloned() else {
            return Err((
                "invalid_input".into(),
                format!("unknown winner_candidate '{winner_label}'"),
            ));
        };

        // TOCTOU guard: re-verify winner's full AuditSnapshotRef before promotion!
        let live_winner_digest = compute_unit_diff_digest(
            &winner.worktree_path,
            Some(&winner.base_commit_sha),
            None,
        );
        if winner.diff_digest.as_deref() != Some(live_winner_digest.as_str())
            || run.audit_config_version != winner.audit_config_version
        {
            let _ = core
                .store
                .supersede_audit_verdicts(run_id, milestone_scope, Some(expected_round))
                .await;
            {
                let mut g = core.orchestration.boost_runtime.lock();
                if let Some(st) = g.get_mut(&rt_key) {
                    st.exploration_challenger_dispatched = false;
                    if st.active_worker_run_id.as_deref() == Some(binding.worker_run_id.as_str()) {
                        st.active_worker_run_id = None;
                    }
                    if let Some(cs) = st.candidates.iter_mut().find(|c| c.label == winner_label) {
                        cs.finished = false;
                        cs.l1_passed = None;
                        cs.diff_digest = None;
                    }
                    st.phase = BoostPhase::Exploring;
                }
            }
            return Err((
                "handoff_validation_failed".into(),
                format!(
                    "exploration winner '{winner_label}' tree or audit_config_version drifted since Layer 1 snapshot"
                ),
            ));
        }

        let winner_head =
            commit_if_dirty_child(&winner.worktree_path, &format!("{run_id}-{winner_label}"))?;
        let merge_err = match core.worktrees.merge_into_worktree(
            &rt.integration_worktree,
            &project.primary_repo_path,
            &winner.branch,
            &format!("swarmoo({run_id}): promote {winner_label}"),
        ) {
            Ok(_) => {
                let contained = run_git(
                    Some(&rt.integration_worktree),
                    &["merge-base", "--is-ancestor", &winner_head, "HEAD"],
                )
                .is_ok();
                if contained {
                    None
                } else {
                    Some(format!(
                        "integration HEAD does not contain promoted winner commit {winner_head}"
                    ))
                }
            }
            Err(e) => Some(e.to_string()),
        };
        if let Some(err_msg) = merge_err {
            // Preserve winner worktree on conflict; never checkpoint or mark Completed!
            run.status = OrchestrationRunStatus::Escalated;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
            post_orch_inbox(
                core,
                &run.project_id,
                InboxCategory::Blocker,
                serde_json::json!({
                    "kind": "boost_merge_conflict",
                    "run_id": run.id,
                    "winner_candidate": winner_label,
                    "error": err_msg,
                }),
            )
            .await;
            if let Ok(detail) = get_run(core, run_id) {
                core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
            }
            return Err((
                "merge_conflict".into(),
                format!("failed to merge winner '{winner_label}': {err_msg}"),
            ));
        }

        for c in &rt.candidates {
            let _ = core
                .worktrees
                .teardown(&project.primary_repo_path, &c.worktree_path, true);
        }

        let winner_l1_passed = winner.l1_passed.unwrap_or(false);
        let snap = AuditSnapshotRef {
            audited_diff_digest: winner.diff_digest.clone().unwrap_or_default(),
            audited_base_commit_sha: Some(winner.base_commit_sha.clone()),
            audit_config_version: run.audit_config_version,
        };
        let verdict = AuditVerdict {
            id: format!("av-{}-{milestone_scope}-r{expected_round}-challenge", run.id),
            run_id: run.id.clone(),
            milestone_scope: milestone_scope.to_string(),
            audit_attempt: expected_round,
            layer: AuditLayer::Challenge,
            snapshot: snap,
            superseded: false,
            auditor_run_id: Some(binding.worker_run_id.clone()),
            auditor_engine: auditor_run.map(|w| w.engine),
            approved: active_blockers == 0 && winner_l1_passed,
            winner_candidate: Some(winner_label.clone()),
            summary: summary.clone(),
            findings: findings.clone(),
            evidence_json: serde_json::json!({ "winner_l1_passed": winner_l1_passed }),
            created_at: now,
        };
        core.store
            .upsert_audit_verdict(verdict.clone())
            .await
            .map_err(err_store)?;
        core.emit_event(IpcEvent::OrchestrationAuditRecorded {
            run_id: run.id.clone(),
            milestone_scope: milestone_scope.to_string(),
            layer: AuditLayer::Challenge,
            attempt: expected_round,
            approved: verdict.approved,
        });

        {
            let mut g = core.orchestration.boost_runtime.lock();
            if let Some(st) = g.get_mut(&rt_key) {
                st.candidates.clear();
                if st.active_worker_run_id.as_deref() == Some(binding.worker_run_id.as_str()) {
                    st.active_worker_run_id = None;
                }
                st.last_author_run_id = winner.author_run_id;
                st.last_author_session_id = winner.author_session_id;
                st.last_author_engine = winner.author_engine;
            }
        }

        if winner_l1_passed {
            checkpoint_best_if_git(
                core,
                &mut run,
                &project,
                &rt.integration_worktree,
                winner.diff_digest.as_deref().unwrap_or(""),
            )
            .await;
        }
        if winner_l1_passed && active_blockers == 0 {
            complete_boost(core, &mut run, &project).await;
        } else if run.current_round >= run.config.max_rounds {
            halt_boost(core, &mut run, &project, &rt_key, StopReason::MaxRoundsReached, &summary).await;
        } else {
            run.current_round = run.current_round.saturating_add(1);
            set_boost_phase_in_cursor(&mut run, BoostPhase::Improving);
            let _ = core.store.upsert_orchestration_run(run).await;
            let mut g = core.orchestration.boost_runtime.lock();
            if let Some(st) = g.get_mut(&rt_key) {
                st.phase = BoostPhase::Improving;
                st.feedback_prompt = Some(format!(
                    "Winner {winner_label} promoted (l1_passed={winner_l1_passed}). Remaining feedback:\n{summary}\n{findings:?}"
                ));
            }
            drop(g);
            core.notify_scheduler();
        }
        return Ok(verdict);
    }

    // Single-track Boost challenge verdict: enforce TOCTOU AuditSnapshotRef binding!
    let expected_snap = rt.active_snapshot.ok_or_else(|| {
        ("invalid_state_transition".into(), "no active L1 snapshot bound".into())
    })?;
    let live_digest = compute_unit_diff_digest(
        &rt.integration_worktree,
        rt.base_commit_sha.as_deref(),
        if rt.is_git { None } else { rt.pre_snapshot.as_ref() },
    );
    if live_digest != expected_snap.audited_diff_digest
        || run.audit_config_version != expected_snap.audit_config_version
    {
        let _ = core
            .store
            .supersede_audit_verdicts(run_id, milestone_scope, Some(expected_round))
            .await;
        return Err((
            "handoff_validation_failed".into(),
            "tree or audit_config_version drifted since Layer 1 snapshot".into(),
        ));
    }

    let verdict = AuditVerdict {
        id: format!("av-{}-{milestone_scope}-r{expected_round}-challenge", run.id),
        run_id: run.id.clone(),
        milestone_scope: milestone_scope.to_string(),
        audit_attempt: expected_round,
        layer: AuditLayer::Challenge,
        snapshot: expected_snap.clone(),
        superseded: false,
        auditor_run_id: Some(binding.worker_run_id.clone()),
        auditor_engine: auditor_run.map(|w| w.engine),
        approved: active_blockers == 0,
        winner_candidate,
        summary: summary.clone(),
        findings: findings.clone(),
        evidence_json: serde_json::json!({ "active_blockers": active_blockers }),
        created_at: now,
    };
    core.store
        .upsert_audit_verdict(verdict.clone())
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: run.id.clone(),
        milestone_scope: milestone_scope.to_string(),
        layer: AuditLayer::Challenge,
        attempt: expected_round,
        approved: verdict.approved,
    });

    if active_blockers == 0 {
        if let Some(ref ms_id) = rt.nested_milestone_id {
            let last_eng = rt.last_author_engine;
            crate::orchestrator::teamwork::begin_milestone_audit(core, &run.id, ms_id, last_eng)
                .await;
            return Ok(verdict);
        }
        checkpoint_best_if_git(
            core,
            &mut run,
            &project,
            &rt.integration_worktree,
            &expected_snap.audited_diff_digest,
        )
        .await;
        complete_boost(core, &mut run, &project).await;
        return Ok(verdict);
    }

    // Track best verified commit (L1 passed, fewest active blockers, tie breaks to newer round).
    let should_checkpoint = rt
        .best_blocker_count
        .is_none_or(|prev| active_blockers <= prev);
    if should_checkpoint && rt.nested_milestone_id.is_none() {
        checkpoint_best_if_git(
            core,
            &mut run,
            &project,
            &rt.integration_worktree,
            &expected_snap.audited_diff_digest,
        )
        .await;
        let mut g = core.orchestration.boost_runtime.lock();
        if let Some(st) = g.get_mut(&rt_key) {
            st.best_blocker_count = Some(active_blockers);
        }
    }

    if rt.nested_milestone_id.is_none() && run.consecutive_plateau_rounds >= run.config.plateau_limit {
        halt_boost(core, &mut run, &project, &rt_key, StopReason::PlateauDetected, &summary).await;
    } else if expected_round >= run.config.max_rounds {
        halt_boost(core, &mut run, &project, &rt_key, StopReason::MaxRoundsReached, &summary).await;
    } else if let Some(reason) = budget_stop_reason(
        &run.config,
        run.total_input_tokens,
        run.total_output_tokens,
        run.created_at,
        now,
    ) {
        halt_boost(core, &mut run, &project, &rt_key, reason, &summary).await;
    } else {
        if rt.nested_milestone_id.is_none() {
            run.current_round = run.current_round.saturating_add(1);
            set_boost_phase_in_cursor(&mut run, BoostPhase::Improving);
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run).await;
        }
        {
            let mut g = core.orchestration.boost_runtime.lock();
            if let Some(st) = g.get_mut(&rt_key) {
                st.phase = BoostPhase::Improving;
                if st.active_worker_run_id.as_deref() == Some(binding.worker_run_id.as_str()) {
                    st.active_worker_run_id = None;
                }
                st.active_snapshot = None;
                st.feedback_prompt = Some(format!("{summary}\n{}", format_findings(&findings)));
            }
        }
        if let Ok(detail) = get_run(core, run_id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
        }
        core.notify_scheduler();
    }

    Ok(verdict)
}

/// Evaluates Boost convergence after a human `Accept`/`Drop` adjudication on `__boost__`.
/// Completes the Boost run if L1 passed, snapshot matches, and active `BLOCKER`s dropped to 0.
pub(crate) async fn evaluate_boost_adjudication(
    core: &Arc<DaemonCore>,
    run_id: &str,
    audit_attempt: u32,
) -> Result<(), (String, String)> {
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if run.status.is_terminal() {
        return Ok(());
    }
    let project = core
        .store
        .get_project(&run.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let verdicts: Vec<AuditVerdict> = core
        .store
        .list_audit_verdicts(run_id, Some(STANDALONE_BOOST_SCOPE), false)
        .map_err(err_store)?
        .into_iter()
        .filter(|v| v.audit_attempt == audit_attempt)
        .collect();
    let Some(l1) = verdicts
        .iter()
        .find(|v| v.layer == AuditLayer::DeterministicRatchet && v.approved)
    else {
        return Ok(());
    };
    let Some(ch) = verdicts
        .iter()
        .find(|v| v.layer == AuditLayer::Challenge && v.snapshot == l1.snapshot)
    else {
        return Ok(());
    };
    let active_blockers = crate::orchestrator::audit::count_active_blockers(&ch.findings);
    if active_blockers > 0 {
        return Ok(());
    }
    let is_git = is_git_project_ready(&project);
    let int_wt = core
        .orchestration
        .boost_runtime
        .lock()
        .get(run_id)
        .map(|rt| rt.integration_worktree.clone())
        .unwrap_or_else(|| {
            if is_git {
                core.paths
                    .worktree_dir(&project.id, &format!("orch-{}", run.id))
            } else {
                project.primary_repo_path.clone()
            }
        });
    let pre_snap = core
        .orchestration
        .boost_runtime
        .lock()
        .get(run_id)
        .and_then(|rt| rt.pre_snapshot.clone());
    let live_digest = compute_unit_diff_digest(
        &int_wt,
        if is_git { run.base_commit_sha.as_deref() } else { None },
        if is_git { None } else { pre_snap.as_ref() },
    );
    if live_digest != l1.snapshot.audited_diff_digest
        || run.audit_config_version != l1.snapshot.audit_config_version
    {
        return Ok(());
    }
    checkpoint_best_if_git(core, &mut run, &project, &int_wt, &live_digest).await;
    complete_boost(core, &mut run, &project).await;
    Ok(())
}

async fn checkpoint_best_if_git(
    core: &Arc<DaemonCore>,
    run: &mut OrchestrationRunRecord,
    project: &Project,
    int_wt: &std::path::Path,
    diff_digest: &str,
) {
    if !is_git_project_ready(project) {
        return;
    }
    let _ = crate::scheduler::auto_commit_worktree_changes(int_wt, &run.id);
    if let Ok(sha) = core.worktrees.commit_checkpoint(
        int_wt,
        &project.primary_repo_path,
        &CheckpointTrailer {
            run_id: run.id.clone(),
            milestone_id: STANDALONE_BOOST_SCOPE.to_string(),
            diff_digest: if diff_digest.is_empty() {
                "0".repeat(64)
            } else {
                diff_digest.to_string()
            },
            attempt: run.current_round,
        },
        &format!("swarmoo({}): verified round {}", run.id, run.current_round),
    ) {
        run.best_verified_commit_sha = Some(sha);
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
    }
}

async fn complete_boost(
    core: &Arc<DaemonCore>,
    run: &mut OrchestrationRunRecord,
    project: &Project,
) {
    let now = core.now_utc_ts();
    let landing_status = if let Some(ref br) = run.branch
        && is_git_project_ready(project)
    {
        core.worktrees
            .land_branch(&project.primary_repo_path, br, run.config.merge_policy)
            .ok()
    } else {
        None
    };
    run.status = OrchestrationRunStatus::Completed;
    run.landing_status = landing_status.clone();
    run.finished_at = Some(now);
    run.updated_at = now;
    let _ = core.store.upsert_orchestration_run(run.clone()).await;

    let lease_task = format!("{}:boost", run.id);
    core.scheduler.leases.lock().release_for_task(&lease_task);
    let _ = core.store.release_scope_lease(&lease_task).await;
    core.orchestration.boost_runtime.lock().remove(&run.id);

    post_orch_inbox(
        core,
        &run.project_id,
        InboxCategory::Deliverable,
        serde_json::json!({
            "kind": "orchestration_deliverable",
            "run_id": run.id,
            "strategy": "boost",
            "branch": run.branch,
            "best_verified_commit_sha": run.best_verified_commit_sha,
            "landing_status": landing_status,
        }),
    )
    .await;
    if let Ok(detail) = get_run(core, &run.id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
    }
}

async fn halt_boost(
    core: &Arc<DaemonCore>,
    run: &mut OrchestrationRunRecord,
    project: &Project,
    rt_key: &str,
    reason: StopReason,
    detail: &str,
) {
    let now = core.now_utc_ts();
    let nested_ms_id = core
        .orchestration
        .boost_runtime
        .lock()
        .get(rt_key)
        .and_then(|st| st.nested_milestone_id.clone());

    if let Some(ms_id) = nested_ms_id {
        if let Ok(Some(mut ms)) = core.store.get_orchestration_milestone(&run.id, &ms_id) {
            ms.status = swarmoo_core::MilestoneStatus::Escalated;
            ms.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                run_id: run.id.clone(),
                milestone: ms,
            });
        }
        run.status = OrchestrationRunStatus::Escalated;
        run.stop_reason = Some(reason);
        run.updated_at = now;
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
        let lease_task = format!("{}:ms:{ms_id}", run.id);
        core.scheduler.leases.lock().release_for_task(&lease_task);
        let _ = core.store.release_scope_lease(&lease_task).await;
        core.orchestration.boost_runtime.lock().remove(rt_key);
        post_orch_inbox(
            core,
            &run.project_id,
            InboxCategory::Blocker,
            serde_json::json!({
                "kind": "boost_stopped_by_limit",
                "run_id": run.id,
                "milestone_id": ms_id,
                "stop_reason": reason,
                "detail": detail,
            }),
        )
        .await;
        if let Ok(d) = get_run(core, &run.id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
        }
        return;
    }

    // Roll back unverified edits on the integration worktree to best_verified_commit_sha.
    let int_wt = core
        .orchestration
        .boost_runtime
        .lock()
        .get(rt_key)
        .map(|rt| rt.integration_worktree.clone());
    if let Some(ref best_sha) = run.best_verified_commit_sha
        && let Some(ref wt) = int_wt
        && is_git_project_ready(project)
        && wt != &project.primary_repo_path
        && wt.exists()
    {
        let _ = run_git(Some(wt), &["reset", "--hard", best_sha]);
        let _ = run_git(Some(wt), &["clean", "-fd"]);
    }

    set_boost_phase_in_cursor(run, BoostPhase::Improving);
    run.status = OrchestrationRunStatus::StoppedByLimit;
    run.stop_reason = Some(reason);
    run.updated_at = now;
    let _ = core.store.upsert_orchestration_run(run.clone()).await;

    let lease_task = format!("{}:boost", run.id);
    core.scheduler.leases.lock().release_for_task(&lease_task);
    let _ = core.store.release_scope_lease(&lease_task).await;
    // Keep boost_runtime alive (reset to Improving) so Resume + budget_top_up continues cleanly.
    if let Some(st) = core.orchestration.boost_runtime.lock().get_mut(rt_key) {
        st.phase = BoostPhase::Improving;
        st.active_worker_run_id = None;
        st.active_snapshot = None;
    }

    post_orch_inbox(
        core,
        &run.project_id,
        InboxCategory::Blocker,
        serde_json::json!({
            "kind": "boost_stopped_by_limit",
            "run_id": run.id,
            "stop_reason": reason,
            "branch": run.branch,
            "best_verified_commit_sha": run.best_verified_commit_sha,
            "detail": detail,
        }),
    )
    .await;
    if let Ok(d) = get_run(core, &run.id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
    }
}

fn phase_str(phase: BoostPhase) -> &'static str {
    match phase {
        BoostPhase::Exploring => "exploring",
        BoostPhase::Generating => "generating",
        BoostPhase::VerifyingL1 => "verifying_l1",
        BoostPhase::Challenging => "challenging",
        BoostPhase::Improving => "improving",
        BoostPhase::Verifying => "verifying",
    }
}

fn format_findings(findings: &[ReviewFinding]) -> String {
    let mut out = BTreeMap::<String, String>::new();
    for (i, f) in findings.iter().enumerate() {
        out.insert(
            format!("{i:02}"),
            format!(
                "[{:?}] {}:{} - {}",
                f.severity,
                f.file.as_deref().unwrap_or("?"),
                f.line.unwrap_or(0),
                f.rationale
            ),
        );
    }
    out.into_values().collect::<Vec<_>>().join("\n")
}
