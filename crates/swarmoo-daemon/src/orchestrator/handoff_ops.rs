use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use swarmoo_core::{
    AuditSummaryRef, BotRole, CheckpointCommit, DistilledContextLayer, DistillerStatus,
    GenerationHandoff, HandoffKind, IpcEvent, MilestoneRecord, MilestoneStatus, ModelSlot,
    OrchestrationGenerationRecord, OrchestrationRunStatus, OrchestrationStrategy, Project,
    RatchetLedgerEntry, ResolvedCapabilityBundle, ReviewSeverity, StopReason, TaskStatus,
    WorkerRunRecord, WorkerRunRole, WorkerRunStatus, contains_unredacted_secret, redact_host_paths,
    redact_secrets,
};
use swarmoo_memory::{
    BundleHotMemoryInput, GenerationRotationInput, GenerationRotationPolicy, HandoffBuildInput,
    HandoffBuilder, HandoffHotMemoryInput, LiveDbHandoffState, MemoryError, RotationEvaluator,
    compile_hot_memory_with_handoff, estimate_tokens, truncate_to_tokens,
    validate_handoff_for_resume, write_audit_mirror, write_failover_handoff_mirror,
    write_generation_handoff_mirror, write_plan_mirror,
};
use swarmoo_store::OrchestrationRunRecord;
use swarmoo_worktree::run_git;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::core::{DaemonCore, err_store};
use crate::orchestrator::{
    OrchSpawnParams, artifacts_dir_for, compute_unit_diff_digest, get_run, make_synthetic_task,
};
use crate::ratchet::FileSnapshot;
use crate::scheduler::{EngineRouter, resolve_model_and_effort_pub};

/// Preflight guard rejecting runs whose immutable objective + hard constraints exceed the
/// Priority-0 floor of `hot_memory_budget` before any Worker is dispatched.
pub fn validate_hot_budget_preflight(
    objective: &str,
    constraints: &[String],
    hot_memory_budget: usize,
) -> Result<(), (String, String)> {
    // Mirrors Priority-0 reserve inside `swarmoo_memory::compile_hot_memory_with_handoff`:
    // role_reserve (48) + on_demand_reserve (250) + bb_reserve (100) + handoff header overhead (~80).
    let header_and_floors = 48usize + 250 + 100 + 80;
    let mandatory_text = format!("{objective}\n{}", constraints.join("\n"));
    let needed = estimate_tokens(&mandatory_text);
    if needed + header_and_floors > hot_memory_budget {
        return Err((
            "constraints_exceed_hot_budget".into(),
            format!(
                "immutable objective + constraints require ~{needed} tokens (+{header_and_floors} reserved floors) exceeding hot_memory_budget={hot_memory_budget}"
            ),
        ));
    }
    Ok(())
}

/// Validates free-text human/planner input strictly against `contains_unredacted_secret`.
pub fn reject_if_secret(field: &str, text: &str) -> Result<(), (String, String)> {
    if contains_unredacted_secret(text) {
        return Err((
            "secret_detected_in_input".into(),
            format!("secret pattern detected in {field}"),
        ));
    }
    Ok(())
}

/// Compiles Priority-0 Hot Memory incorporating a validated `GenerationHandoff`.
/// Never falls back to a handoff-less bare role prompt on overflow.
pub fn compile_orch_hot_memory(
    bundle: &ResolvedCapabilityBundle,
    handoff: &GenerationHandoff,
    active_milestone_id: Option<&str>,
    assignment_lines: Vec<String>,
    project_constraints: Vec<String>,
    blackboard_pointers: Vec<String>,
    hot_memory_budget: usize,
) -> Result<String, (String, String)> {
    let bundle_input = BundleHotMemoryInput {
        bundle,
        assignment_lines,
        project_constraints,
        blackboard_pointers,
    };
    let input = HandoffHotMemoryInput {
        bundle_input: &bundle_input,
        handoff,
        active_milestone_id,
    };
    compile_hot_memory_with_handoff(&input, hot_memory_budget).map_err(|err| match err {
        MemoryError::ConstraintsExceedHotBudget { .. } => (
            "constraints_exceed_hot_budget".into(),
            err.to_string(),
        ),
        other => ("memory_error".into(), other.to_string()),
    })
}

/// Builds the authoritative SQLite partition snapshot verified at generation-entry transitions.
pub fn build_live_db_state(
    core: &DaemonCore,
    run: &OrchestrationRunRecord,
    expected_generation: u32,
) -> Result<LiveDbHandoffState, (String, String)> {
    let milestones = core
        .store
        .list_orchestration_milestones(&run.id)
        .map_err(err_store)?;
    let tasks = core
        .store
        .list_tasks_by_orchestration(&run.id, None)
        .map_err(err_store)?;

    let mut completed_milestone_ids = BTreeSet::new();
    let mut all_non_cancelled_milestone_ids = BTreeSet::new();
    for m in milestones {
        if m.status == MilestoneStatus::Cancelled {
            continue;
        }
        all_non_cancelled_milestone_ids.insert(m.id.clone());
        if m.status == MilestoneStatus::Completed {
            completed_milestone_ids.insert(m.id);
        }
    }

    let mut completed_task_ids = BTreeSet::new();
    let mut all_non_cancelled_task_ids = BTreeSet::new();
    for t in tasks {
        let is_cancelled = t.status == TaskStatus::Escalated
            && t.pow_status.as_deref() == Some("cancelled");
        if is_cancelled {
            continue;
        }
        all_non_cancelled_task_ids.insert(t.id.clone());
        if t.status == TaskStatus::Done {
            completed_task_ids.insert(t.id);
        }
    }

    Ok(LiveDbHandoffState {
        run_id: run.id.clone(),
        expected_generation,
        objective: run.objective.clone(),
        persisted_constraints: run.constraints.clone(),
        completed_milestone_ids,
        all_non_cancelled_milestone_ids,
        completed_task_ids,
        all_non_cancelled_task_ids,
    })
}

/// Builds and validates a Dual-Layer `GenerationHandoff` (Layer A deterministic SQLite/Git truth
/// + optional bounded read-only `HandoffDistiller` Layer B degrading cleanly on timeout/failure).
#[allow(clippy::too_many_arguments)]
pub async fn build_and_validate_handoff(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    worktree_path: &Path,
    base_commit_sha: Option<&str>,
    pre_snapshot: Option<&FileSnapshot>,
    generation_from: u32,
    generation_to: u32,
    handoff_kind: HandoffKind,
    run_distiller: bool,
) -> Result<GenerationHandoff, (String, String)> {
    let milestones = core
        .store
        .list_orchestration_milestones(&run.id)
        .map_err(err_store)?;
    let tasks = core
        .store
        .list_tasks_by_orchestration(&run.id, None)
        .map_err(err_store)?;
    let verdicts = core
        .store
        .list_audit_verdicts(&run.id, None, false)
        .map_err(err_store)?;

    let mut completed_milestone_ids = BTreeSet::new();
    let mut remaining_milestone_ids = BTreeSet::new();
    let mut checkpoint_commits = Vec::new();
    for m in &milestones {
        if m.status == MilestoneStatus::Cancelled {
            continue;
        }
        if m.status == MilestoneStatus::Completed {
            completed_milestone_ids.insert(m.id.clone());
            if let Some(ref sha) = m.checkpoint_commit_sha {
                checkpoint_commits.push(CheckpointCommit {
                    milestone_id: m.id.clone(),
                    commit_sha: sha.clone(),
                });
            }
        } else {
            remaining_milestone_ids.insert(m.id.clone());
        }
    }

    let mut completed_task_ids = BTreeSet::new();
    let mut remaining_task_ids = BTreeSet::new();
    for t in &tasks {
        let is_cancelled = t.status == TaskStatus::Escalated
            && t.pow_status.as_deref() == Some("cancelled");
        if is_cancelled {
            continue;
        }
        if t.status == TaskStatus::Done {
            completed_task_ids.insert(t.id.clone());
        } else {
            remaining_task_ids.insert(t.id.clone());
        }
    }

    let head_commit_sha = base_commit_sha.and_then(|_| {
        run_git(Some(worktree_path), &["rev-parse", "HEAD"])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    });
    let git_diff_stat = if base_commit_sha.is_some() {
        run_git(Some(worktree_path), &["diff", "--stat", base_commit_sha.unwrap_or("HEAD")])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let diff_digest = compute_unit_diff_digest(worktree_path, base_commit_sha, pre_snapshot);

    let mut ratchet_ledger = Vec::new();
    let mut audit_ledger = Vec::new();
    for v in &verdicts {
        let open_blockers = v
            .findings
            .iter()
            .filter(|f| {
                f.severity == ReviewSeverity::Blocker
                    && f.adjudication != Some(swarmoo_core::FindingAdjudication::Drop)
            })
            .count();
        audit_ledger.push(AuditSummaryRef {
            milestone_scope: v.milestone_scope.clone(),
            audit_attempt: v.audit_attempt,
            layer: v.layer,
            approved: v.approved,
            open_blockers,
            diff_digest: v.snapshot.audited_diff_digest.clone(),
        });
        if v.layer == swarmoo_core::AuditLayer::DeterministicRatchet {
            ratchet_ledger.push(RatchetLedgerEntry {
                id: format!("{}:attempt-{}", v.milestone_scope, v.audit_attempt),
                kind: "deterministic_ratchet".into(),
                passed: v.approved,
                summary: redact_secrets(&v.summary),
                verified_by_daemon: true,
            });
        }
    }

    let (raw_distilled, distiller_status) = if run_distiller {
        run_bounded_distiller(core, run, project, worktree_path, &diff_digest).await
    } else {
        (None, DistillerStatus::Skipped)
    };

    let handoff_id = match handoff_kind {
        HandoffKind::Failover => format!("fo-{}", &Uuid::new_v4().simple().to_string()[..12]),
        _ => format!("ho-{}-g{generation_to}-{}", run.id, &Uuid::new_v4().simple().to_string()[..8]),
    };

    let handoff = HandoffBuilder::build(HandoffBuildInput {
        id: handoff_id,
        run_id: run.id.clone(),
        generation_from,
        generation_to,
        handoff_kind,
        created_at: core.now_utc_ts(),
        immutable_goal: run.objective.clone(),
        hard_constraints: run.constraints.clone(),
        completed_milestone_ids,
        completed_task_ids,
        remaining_milestone_ids,
        remaining_task_ids,
        branch: run.branch.clone(),
        base_commit_sha: base_commit_sha.map(str::to_string),
        head_commit_sha,
        checkpoint_commits,
        git_diff_stat,
        diff_digest,
        ratchet_ledger,
        audit_ledger,
        raw_distilled,
        distiller_status,
        distiller_max_tokens: run.config.distiller_max_tokens,
    })
    .map_err(|e| (e.code().into(), e.to_string()))?;

    let live_db = build_live_db_state(core, run, generation_to)?;
    validate_handoff_for_resume(&handoff, &live_db)
        .map_err(|e| ("handoff_validation_failed".into(), format!("{}: {e}", e.code())))?;

    Ok(handoff)
}

async fn run_bounded_distiller(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    worktree_path: &Path,
    diff_digest: &str,
) -> (Option<DistilledContextLayer>, DistillerStatus) {
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    let Some(&engine) = candidates.first() else {
        return (
            None,
            DistillerStatus::Degraded {
                reason: "no healthy engine for handoff distiller".into(),
            },
        );
    };
    let tiering = core.effective_project_tiering(project);
    let (model, effort) = resolve_model_and_effort_pub(
        &tiering,
        ModelSlot::AutomationSummarizer,
        engine,
    );
    let worker_run_id = format!("distill-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let prompt = format!(
        "Distill context for orchestration run {} (generation {}, diff_digest={diff_digest}). Respond ONLY with JSON containing keys key_decisions, dead_ends, open_risks, recommended_next_action.",
        run.id, run.current_generation
    );
    let task = make_synthetic_task(
        &project.id,
        &format!("{}:distill", run.id),
        "handoff distiller",
        &prompt,
        &format!("distill:{}", run.id),
        vec![],
        vec![],
        &run.id,
        None,
    );
    let timeout = Duration::from_secs(run.config.distiller_timeout_secs.max(1));
    let (tx, rx) = oneshot::channel::<(Option<String>, bool, bool, Option<String>)>();
    let text_buf = Arc::new(parking_lot::Mutex::new(String::new()));
    let text_buf_cb = Arc::clone(&text_buf);

    let spawn_res = spawn_orchestration_worker_with_text_capture(
        core,
        OrchSpawnParams {
            run_id: worker_run_id,
            orchestration_run_id: run.id.clone(),
            milestone_id: None,
            milestone_scope: None,
            audit_attempt: None,
            audit_layer: None,
            generation: Some(run.current_generation),
            handoff_id: None,
            project: project.clone(),
            task,
            role: WorkerRunRole::HandoffDistiller,
            read_only: true,
            engine,
            model,
            effort,
            fallback_warning: None,
            worktree_path: worktree_path.to_path_buf(),
            branch: run.branch.clone(),
            extra_read_dirs: vec![],
            resume_session_id: None,
            parent_run_id: None,
            attempt: 1,
            prompt,
            timeout: Some(timeout),
            now: core.now_utc_ts(),
        },
        text_buf_cb,
        move |outcome| {
            let captured = text_buf.lock().clone();
            let _ = tx.send((
                if captured.trim().is_empty() {
                    None
                } else {
                    Some(captured)
                },
                outcome.timed_out,
                outcome.saw_rate_limit,
                outcome.error_summary,
            ));
        },
    )
    .await;

    if let Err((code, msg)) = spawn_res {
        return (
            None,
            DistillerStatus::Degraded {
                reason: format!("distiller spawn failed ({code}): {}", redact_secrets(&msg)),
            },
        );
    }

    let Ok((maybe_text, timed_out, rate_limited, err_sum)) =
        tokio::time::timeout(timeout + Duration::from_secs(2), rx).await
            .map_err(|_| ())
            .and_then(|r| r.map_err(|_| ()))
    else {
        return (
            None,
            DistillerStatus::Degraded {
                reason: "distiller timed out".into(),
            },
        );
    };
    if timed_out {
        return (
            None,
            DistillerStatus::Degraded {
                reason: format!("distiller exceeded {}s timeout", run.config.distiller_timeout_secs),
            },
        );
    }
    if rate_limited {
        return (
            None,
            DistillerStatus::Degraded {
                reason: "distiller hit rate limit".into(),
            },
        );
    }
    if let Some(err) = err_sum {
        return (
            None,
            DistillerStatus::Degraded {
                reason: format!("distiller failed: {}", redact_secrets(&err)),
            },
        );
    }
    let Some(raw) = maybe_text else {
        return (
            None,
            DistillerStatus::Degraded {
                reason: "distiller produced empty output".into(),
            },
        );
    };
    let Some(parsed) = parse_distilled_json(&raw, run.config.distiller_max_tokens) else {
        return (
            None,
            DistillerStatus::Degraded {
                reason: "distiller emitted invalid JSON".into(),
            },
        );
    };
    (Some(parsed), DistillerStatus::Succeeded)
}

async fn spawn_orchestration_worker_with_text_capture<F>(
    core: &Arc<DaemonCore>,
    params: OrchSpawnParams,
    text_buf: Arc<parking_lot::Mutex<String>>,
    on_done: F,
) -> Result<(), (String, String)>
where
    F: FnOnce(crate::worker_runner::WorkerStreamOutcome) + Send + 'static,
{
    let bundle = crate::scheduler::resolve_or_load_bundle(
        core,
        &params.project,
        &params.task,
        params.role,
        BotRole::Reviewer,
    )?;
    let profile_dir = core.paths.profile_dir(&params.run_id);
    let hot_context_path = profile_dir.join("hot_context.md");
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("swarmoo"));
    let worker_token = core.worker_tokens.issue(crate::orchestrator::auth::WorkerTokenBinding {
        worker_run_id: params.run_id.clone(),
        role: params.role,
        read_only: true,
        run_id: Some(params.orchestration_run_id.clone()),
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: Some(profile_dir.clone()),
    });
    let plan = swarmoo_cli_adapter::build_worker_launch_plan(&swarmoo_cli_adapter::WorkerLaunchSpec {
        paths: core.paths.clone(),
        run_id: params.run_id.clone(),
        task_id: params.task.id.clone(),
        project_id: params.project.id.clone(),
        engine: params.engine,
        role: params.role,
        safety_mode: params.project.safety_mode,
        read_only: true,
        bundle_hash: bundle.bundle_hash.clone(),
        swarmoo_exe: exe,
        real_path: crate::core::augmented_user_path(),
        shim_dir: None,
        worktree_path: params.worktree_path.clone(),
        extra_read_dirs: vec![],
        model: params.model.clone(),
        effort: params.effort.clone(),
        hot_context_path,
        hot_context_body: bundle.prompt_body,
        prompt: params.prompt,
        resume_session_id: None,
        orchestration_run_id: Some(params.orchestration_run_id.clone()),
        milestone_id: None,
        generation: params.generation,
        handoff_id: None,
        worker_token: Some(worker_token.clone()),
    })
    .map_err(|e| {
        core.worker_tokens.revoke(&worker_token);
        ("adapter_error".into(), e.to_string())
    })?;

    let mut run_rec = swarmoo_core::WorkerRunRecord {
        id: params.run_id.clone(),
        project_id: params.project.id.clone(),
        task_id: params.task.id,
        parent_run_id: None,
        attempt: 1,
        role: params.role,
        engine: params.engine,
        model: params.model,
        effort: params.effort,
        cli_session_id: None,
        worktree_path: params.worktree_path,
        branch: params.branch,
        bundle_hash: bundle.bundle_hash,
        read_only: true,
        status: swarmoo_core::WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: None,
        error_summary: None,
        started_at: params.now,
        finished_at: None,
        orchestration_run_id: Some(params.orchestration_run_id),
        milestone_id: None,
        generation: params.generation,
    };
    core.store
        .upsert_worker_run(run_rec.clone())
        .await
        .map_err(err_store)?;

    let cancel_rx = core.scheduler.register_cancel(&params.run_id);
    let reap_tx = core.orchestration.register_reap_signal(&params.run_id);
    let mut handle = match core
        .worker_backend
        .spawn(&params.run_id, params.engine, plan)
        .await
    {
        Ok(h) => h,
        Err(err) => {
            core.worker_tokens.revoke(&worker_token);
            let _ = core.scheduler.take_cancel(&params.run_id);
            core.orchestration
                .reap_watchers
                .lock()
                .remove(&params.run_id);
            let _ = reap_tx.send(true);
            run_rec.status = swarmoo_core::WorkerRunStatus::Failed;
            run_rec.error_summary = Some(redact_secrets(&err.to_string()));
            run_rec.finished_at = Some(core.now_utc_ts());
            let _ = core.store.upsert_worker_run(run_rec).await;
            return Err(("worker_spawn_error".into(), err.to_string()));
        }
    };

    let reap_id = run_rec.id.clone();
    let core_task = Arc::clone(core);
    let timeout = params.timeout;
    tokio::spawn(async move {
        let _reap_guard =
            crate::orchestrator::ReapGuard::new(Arc::clone(&core_task), reap_id, reap_tx);
        let outcome = crate::worker_runner::consume_worker_stream(&mut *handle, cancel_rx, timeout, |ev| {
            let tb = Arc::clone(&text_buf);
            async move {
                match ev {
                    swarmoo_cli_adapter::WorkerStreamEvent::TextDelta { text } => {
                        tb.lock().push_str(&text);
                    }
                    swarmoo_cli_adapter::WorkerStreamEvent::TurnCompleted {
                        is_error: false,
                        summary,
                    } if !summary.trim().is_empty() && tb.lock().trim().is_empty() => {
                        tb.lock().push_str(&summary);
                    }
                    _ => {}
                }
            }
        })
        .await;
        core_task.worker_tokens.revoke(&worker_token);
        let _ = core_task.scheduler.take_cancel(&run_rec.id);
        run_rec.input_tokens = outcome.input_tokens;
        run_rec.output_tokens = outcome.output_tokens;
        run_rec.exit_code = outcome.exit_status.exit_code;
        run_rec.finished_at = Some(core_task.now_utc_ts());
        run_rec.error_summary = outcome.error_summary.as_deref().map(redact_secrets);
        run_rec.status = if outcome.cancelled || outcome.timed_out || outcome.exit_status.cancelled {
            swarmoo_core::WorkerRunStatus::Cancelled
        } else if outcome.exit_status.exit_code == Some(0) {
            swarmoo_core::WorkerRunStatus::Succeeded
        } else {
            swarmoo_core::WorkerRunStatus::Failed
        };
        let orch_id = run_rec.orchestration_run_id.clone();
        let in_tok = run_rec.input_tokens;
        let out_tok = run_rec.output_tokens;
        let _ = core_task.store.upsert_worker_run(run_rec).await;
        if let Some(orch_id) = orch_id {
            let _ = core_task
                .store
                .add_orchestration_run_tokens(orch_id, in_tok, out_tok, core_task.now_utc_ts())
                .await;
        }
        on_done(outcome);
    });
    Ok(())
}

fn parse_distilled_json(raw: &str, max_tokens: usize) -> Option<DistilledContextLayer> {
    let trimmed = raw.trim();
    let json_slice = if let Some(s) = trimmed.find('{')
        && let Some(e) = trimmed.rfind('}')
        && e >= s
    {
        &trimmed[s..=e]
    } else {
        trimmed
    };
    let mut parsed: DistilledContextLayer = serde_json::from_str(json_slice).ok()?;
    let scrub = |s: &str| truncate_to_tokens(&redact_host_paths(&redact_secrets(s)), max_tokens);
    parsed.key_decisions = parsed.key_decisions.into_iter().map(|s| scrub(&s)).collect();
    parsed.dead_ends = parsed.dead_ends.into_iter().map(|s| scrub(&s)).collect();
    parsed.open_risks = parsed.open_risks.into_iter().map(|s| scrub(&s)).collect();
    parsed.recommended_next_action = parsed.recommended_next_action.map(|s| scrub(&s));
    Some(parsed)
}

/// Validates an explicit `GenerationHandoff` against the live SQLite partition state for `run`.
pub fn validate_handoff_against_run(
    core: &DaemonCore,
    run: &OrchestrationRunRecord,
    handoff: &GenerationHandoff,
) -> Result<(), (String, String)> {
    let live_db = build_live_db_state(core, run, run.current_generation)?;
    validate_handoff_for_resume(handoff, &live_db)
        .map_err(|e| ("handoff_validation_failed".into(), e.to_string()))
}

/// Loads and validates the active `GenerationHandoff` for `run.current_generation`.
/// Fails closed if `current_generation > 1` lacks a valid handoff or fails SHA-256 / partition checks.
pub fn load_and_validate_active_handoff(
    core: &DaemonCore,
    run: &OrchestrationRunRecord,
) -> Result<Option<GenerationHandoff>, (String, String)> {
    let handoffs = core
        .store
        .list_generation_handoffs(&run.id, true)
        .map_err(err_store)?;
    let latest_for_gen = handoffs
        .into_iter()
        .filter(|h| h.generation_to == run.current_generation)
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    if let Some(ho) = latest_for_gen {
        validate_handoff_against_run(core, run, &ho)?;
        return Ok(Some(ho));
    }
    if run.current_generation > 1 {
        return Err((
            "handoff_validation_failed".into(),
            format!(
                "missing generation handoff for run '{}' generation {}",
                run.id, run.current_generation
            ),
        ));
    }
    Ok(None)
}

/// Executes a full Context Generation rotation (`generation -> generation + 1`) atomically,
/// holding `dispatch_lock` and cancelling/reaping active `generation_from` workers first,
/// then writing external mirrors strictly outside the Git Worktree.
pub async fn rotate_generation(
    core: &Arc<DaemonCore>,
    run_id: &str,
    trigger_reason: &str,
    run_distiller: bool,
) -> Result<GenerationHandoff, (String, String)> {
    let _dispatch_guard = core.orchestration.dispatch_lock.lock().await;
    let initial = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if initial.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot rotate terminal run '{run_id}' ({:?})", initial.status),
        ));
    }

    // Cancel and confirm reap of any active workers from `generation_from` before rotating.
    let active_workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), Some(WorkerRunStatus::Running), None)
        .unwrap_or_default();
    for w in &active_workers {
        core.scheduler.request_cancel(&w.id);
    }
    for w in &active_workers {
        if !crate::orchestrator::cancel_and_confirm_reap(core, &w.id).await {
            return Err((
                "worker_reap_timeout".into(),
                format!("worker '{}' did not finish reaping before rotation", w.id),
            ));
        }
    }

    // Re-read after reaping so token accounting and status reflect completed workers.
    let mut run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    if run.status.is_terminal() {
        return Err((
            "invalid_state_transition".into(),
            format!("cannot rotate terminal run '{run_id}' ({:?})", run.status),
        ));
    }
    if run.current_generation >= run.config.max_generations {
        run.status = OrchestrationRunStatus::StoppedByLimit;
        run.stop_reason = Some(StopReason::MaxGenerationsReached);
        run.updated_at = core.now_utc_ts();
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
        if let Ok(detail) = get_run(core, run_id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
        }
        return Err((
            "invalid_state_transition".into(),
            format!("max_generations ({}) reached", run.config.max_generations),
        ));
    }

    let project = core
        .store
        .get_project(&run.project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
    let wt_path = core
        .orchestration
        .teamwork_runtime
        .lock()
        .get(run_id)
        .map(|rt| rt.integration_worktree.clone())
        .unwrap_or_else(|| {
            if crate::orchestrator::is_git_project_ready(&project) {
                core.paths
                    .worktree_dir(&project.id, &format!("orch-{}", run.id))
            } else {
                project.primary_repo_path.clone()
            }
        });
    let base_sha = run.base_commit_sha.clone();
    let gen_from = run.current_generation;
    let gen_to = gen_from + 1;
    let now = core.now_utc_ts();

    run.status = OrchestrationRunStatus::Rotating;
    run.updated_at = now;
    core.store
        .upsert_orchestration_run(run.clone())
        .await
        .map_err(err_store)?;

    let handoff_kind = if trigger_reason == "milestone_complete" {
        HandoffKind::MilestoneCheckpoint
    } else {
        HandoffKind::GenerationRotation
    };
    let handoff = build_and_validate_handoff(
        core,
        &run,
        &project,
        &wt_path,
        base_sha.as_deref(),
        None,
        gen_from,
        gen_to,
        handoff_kind,
        run_distiller,
    )
    .await?;

    let next_gen = OrchestrationGenerationRecord {
        run_id: run.id.clone(),
        generation: gen_to,
        milestone_id: None,
        trigger_reason: trigger_reason.to_string(),
        turns_executed: 0,
        no_progress_streak: 0,
        input_tokens: 0,
        output_tokens: 0,
        started_at: now,
        ended_at: None,
    };
    core.store
        .commit_generation_handoff_and_transition(
            handoff.clone(),
            Some(now),
            Some(next_gen),
            Some(OrchestrationRunStatus::Running),
            now,
        )
        .await
        .map_err(err_store)?;

    let ext_dir = artifacts_dir_for(core, &run.project_id, &run.id);
    let _ = write_generation_handoff_mirror(&ext_dir, &handoff);
    let milestones = core
        .store
        .list_orchestration_milestones(&run.id)
        .unwrap_or_default();
    let _ = write_plan_mirror(&ext_dir, &run.id, &run.objective, &milestones);

    core.emit_event(IpcEvent::OrchestrationGenerationRotated {
        run_id: run.id.clone(),
        generation: gen_to,
        reason: trigger_reason.to_string(),
        handoff_id: handoff.id.clone(),
    });
    if let Ok(detail) = get_run(core, &run.id) {
        core.emit_event(IpcEvent::OrchestrationUpdated(detail.summary));
    }
    core.notify_scheduler();
    Ok(handoff)
}

/// Updates current generation turn/token/progress counters on worker completion and invokes
/// `RotationEvaluator` across `TokenRatioThreshold`, `TurnLimit`, `NoProgressStall`, and `WallClockWindow`.
/// Returns `true` if a Context Generation rotation was triggered.
pub(crate) async fn record_turn_and_maybe_rotate(
    core: &Arc<DaemonCore>,
    run_id: &str,
    worker: &WorkerRunRecord,
    made_progress: bool,
) -> bool {
    let Ok(Some(run)) = core.store.get_orchestration_run(run_id) else {
        return false;
    };
    if run.strategy != OrchestrationStrategy::Teamwork || run.status != OrchestrationRunStatus::Running {
        return false;
    }
    let now = core.now_utc_ts();
    let mut gen_rec = core
        .store
        .get_orchestration_generation(run_id, run.current_generation)
        .ok()
        .flatten()
        .unwrap_or(OrchestrationGenerationRecord {
            run_id: run_id.to_string(),
            generation: run.current_generation,
            milestone_id: worker.milestone_id.clone(),
            trigger_reason: "initial".into(),
            turns_executed: 0,
            no_progress_streak: 0,
            input_tokens: 0,
            output_tokens: 0,
            started_at: run.created_at,
            ended_at: None,
        });
    gen_rec.turns_executed = gen_rec.turns_executed.saturating_add(1);
    gen_rec.input_tokens = gen_rec.input_tokens.saturating_add(worker.input_tokens);
    gen_rec.output_tokens = gen_rec.output_tokens.saturating_add(worker.output_tokens);
    gen_rec.no_progress_streak = if made_progress {
        0
    } else {
        gen_rec.no_progress_streak.saturating_add(1)
    };
    let _ = core
        .store
        .upsert_orchestration_generation(gen_rec.clone())
        .await;

    let evaluator = RotationEvaluator::new(GenerationRotationPolicy::from(&run.config));
    let decision = evaluator.evaluate(&GenerationRotationInput {
        input_tokens: gen_rec.input_tokens,
        output_tokens: gen_rec.output_tokens,
        context_budget_tokens: run.config.context_budget_tokens,
        turns_executed: gen_rec.turns_executed,
        started_at_secs: gen_rec.started_at,
        now_secs: now,
        milestone_complete: false,
        has_remaining_milestones: false,
        manual_rotate: false,
        no_progress_streak: gen_rec.no_progress_streak,
    });
    if let Some(trigger) = decision.trigger {
        return rotate_generation(core, run_id, trigger.as_str(), true)
            .await
            .is_ok();
    }
    false
}

/// Periodic maintenance check enforcing `WallClockWindow` (and any pending threshold triggers)
/// via `RotationEvaluator` for active `Teamwork` runs.
pub(crate) async fn rotation_wall_clock_tick(core: &Arc<DaemonCore>, now: i64) {
    let Ok(runs) = core
        .store
        .list_orchestration_runs(None, Some(OrchestrationRunStatus::Running), None)
    else {
        return;
    };
    for run in runs
        .into_iter()
        .filter(|r| r.strategy == OrchestrationStrategy::Teamwork)
    {
        let Ok(Some(gen_rec)) = core
            .store
            .get_orchestration_generation(&run.id, run.current_generation)
        else {
            continue;
        };
        let evaluator = RotationEvaluator::new(GenerationRotationPolicy::from(&run.config));
        let decision = evaluator.evaluate(&GenerationRotationInput {
            input_tokens: gen_rec.input_tokens,
            output_tokens: gen_rec.output_tokens,
            context_budget_tokens: run.config.context_budget_tokens,
            turns_executed: gen_rec.turns_executed,
            started_at_secs: gen_rec.started_at,
            now_secs: now,
            milestone_complete: false,
            has_remaining_milestones: false,
            manual_rotate: false,
            no_progress_streak: gen_rec.no_progress_streak,
        });
        if let Some(trigger) = decision.trigger {
            let _ = rotate_generation(core, &run.id, trigger.as_str(), true).await;
        }
    }
}

/// Synthesizes and mirrors an isolated `HandoffKind::Failover` snapshot without advancing `current_generation`.
pub async fn synthesize_failover_handoff(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    worktree_path: &Path,
    pre_snapshot: Option<&FileSnapshot>,
) -> Result<GenerationHandoff, (String, String)> {
    let handoff = build_and_validate_handoff(
        core,
        run,
        project,
        worktree_path,
        run.base_commit_sha.as_deref(),
        pre_snapshot,
        run.current_generation,
        run.current_generation,
        HandoffKind::Failover,
        false,
    )
    .await?;
    core.store
        .insert_generation_handoff(handoff.clone())
        .await
        .map_err(err_store)?;
    let ext_dir = artifacts_dir_for(core, &run.project_id, &run.id);
    let _ = write_failover_handoff_mirror(&ext_dir, &handoff);
    Ok(handoff)
}

/// Fetches a persisted handoff (by explicit `handoff_id`, specific `generation`, or latest rotation)
/// and deterministically regenerates its external mirror if missing.
pub fn get_handoff(
    core: &DaemonCore,
    run_id: &str,
    generation: Option<u32>,
    handoff_id: Option<&str>,
) -> Result<Option<GenerationHandoff>, (String, String)> {
    let run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    let found = if let Some(hid) = handoff_id {
        core.store
            .get_generation_handoff(hid)
            .map_err(err_store)?
            .filter(|h| h.run_id == run_id)
    } else if let Some(gen_num) = generation {
        core.store
            .get_rotation_handoff_for_generation(run_id, gen_num)
            .map_err(err_store)?
    } else {
        core.store
            .get_latest_rotation_handoff(run_id)
            .map_err(err_store)?
    };
    if let Some(ref h) = found {
        let ext_dir = artifacts_dir_for(core, &run.project_id, &run.id);
        match h.handoff_kind {
            HandoffKind::Failover => {
                let _ = write_failover_handoff_mirror(&ext_dir, h);
            }
            _ => {
                let _ = write_generation_handoff_mirror(&ext_dir, h);
            }
        }
    }
    Ok(found)
}

pub(crate) fn mirror_plan(core: &DaemonCore, run: &OrchestrationRunRecord, milestones: &[MilestoneRecord]) {
    let ext_dir = artifacts_dir_for(core, &run.project_id, &run.id);
    let _ = write_plan_mirror(&ext_dir, &run.id, &run.objective, milestones);
}

pub(crate) fn mirror_audit(core: &DaemonCore, run: &OrchestrationRunRecord, milestone_id: &str, attempt: u32) {
    let ext_dir = artifacts_dir_for(core, &run.project_id, &run.id);
    let verdicts: Vec<_> = core
        .store
        .list_audit_verdicts(&run.id, Some(milestone_id), false)
        .unwrap_or_default()
        .into_iter()
        .filter(|v| v.audit_attempt == attempt)
        .collect();
    let _ = write_audit_mirror(&ext_dir, milestone_id, attempt, &verdicts);
}
