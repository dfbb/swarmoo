use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, BotRole, CompletionCriterion, EngineKind,
    FindingAdjudication, InboxCategory, IpcEvent, MilestoneRecord, MilestoneStatus,
    OrchestrationRunStatus, OrchestrationStrategy, Project, ReviewFinding, ReviewSeverity,
    WorkerRunRole, WorkerRunStatus, ops::validate_audit_verdict,
};
use swarmoo_store::OrchestrationRunRecord;
use swarmoo_worktree::{CheckpointTrailer, run_git};
use uuid::Uuid;

use crate::core::{DaemonCore, err_store};
use crate::orchestrator::anti_tamper::{Layer1AuditReq, TestModificationFlag, execute_layer1_audit};
use crate::orchestrator::auth::CallerPrincipal;
use crate::orchestrator::handoff_ops::{mirror_audit, rotate_generation};
use crate::orchestrator::{
    OrchSpawnParams, build_audit_snapshot_ref, commit_if_dirty_child, compute_unit_diff_digest,
    get_run, is_git_project_ready, make_synthetic_task, post_orch_inbox,
    spawn_orchestration_worker,
};
use crate::ratchet::FileSnapshot;
use crate::scheduler::{EngineRouter, load_ratchet_trust_map, resolve_or_load_bundle};

/// Default required audit layers for `Goal` runs per ADR-0005:
/// - `L1 + L2` when `criteria` contains at least one `RatchetPass`
/// - `L1 + L2 + L3` otherwise.
pub fn default_required_audit_layers(criteria: &[CompletionCriterion]) -> Vec<AuditLayer> {
    let has_ratchet = criteria
        .iter()
        .any(|c| matches!(c, CompletionCriterion::RatchetPass { .. }));
    if has_ratchet {
        vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance]
    } else {
        vec![
            AuditLayer::DeterministicRatchet,
            AuditLayer::SpecConformance,
            AuditLayer::AdversarialAudit,
        ]
    }
}

/// Strategy-aware default audit layers: `RatchetPass` omitting L3 is scoped strictly to
/// `entry_alias == Some("goal")`; plain `Teamwork` always defaults to `L1 + L2 + L3`.
pub fn default_required_audit_layers_for_run(
    entry_alias: Option<&str>,
    criteria: &[CompletionCriterion],
) -> Vec<AuditLayer> {
    if entry_alias == Some("goal") {
        default_required_audit_layers(criteria)
    } else {
        vec![
            AuditLayer::DeterministicRatchet,
            AuditLayer::SpecConformance,
            AuditLayer::AdversarialAudit,
        ]
    }
}

/// Ensures `DeterministicRatchet` is always present as the mandatory Layer 1 floor.
pub fn ensure_layer1_mandatory(mut layers: Vec<AuditLayer>) -> Vec<AuditLayer> {
    if !layers.contains(&AuditLayer::DeterministicRatchet) {
        layers.insert(0, AuditLayer::DeterministicRatchet);
    }
    layers
}

/// Runs Layer 1 deterministically against the unmerged Milestone Worktree.
/// Fast-fails before spending LLM tokens on L2/L3.
#[allow(clippy::too_many_arguments)]
pub async fn run_milestone_layer1(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    ms: &MilestoneRecord,
    ms_worktree: &Path,
    pre_snapshot: Option<&FileSnapshot>,
    extra_ratchets: &[swarmoo_core::RatchetSpec],
) -> Result<(bool, AuditSnapshotRef, Option<TestModificationFlag>, String), (String, String)> {
    let is_git = is_git_project_ready(project);
    let task = make_synthetic_task(
        &project.id,
        &format!("{}:ms:{}:l1", run.id, ms.id),
        &ms.title,
        &ms.description,
        &ms.scope,
        ms.write_allowlist.clone(),
        extra_ratchets.to_vec(),
        &run.id,
        Some(ms.id.clone()),
    );
    let bundle = resolve_or_load_bundle(
        core,
        project,
        &task,
        WorkerRunRole::Implementer,
        BotRole::Worker,
    )?;
    let trust = load_ratchet_trust_map(core);
    let l1 = execute_layer1_audit(
        &core.ratchet_executor,
        &Layer1AuditReq {
            bundle: &bundle,
            extra_ratchets,
            worktree_path: ms_worktree,
            primary_repo: &project.primary_repo_path,
            audit_base_commit_sha: if is_git {
                ms.audit_base_commit_sha.as_deref()
            } else {
                None
            },
            write_allowlist: &ms.write_allowlist,
            protected_paths: &ms.protected_paths,
            allow_test_modification: ms.allow_test_modification,
            pre_snapshot: if is_git { None } else { pre_snapshot },
            trust_map: &trust,
            criteria: &ms.criteria,
            store: Some(core.store()),
            project_id: Some(&project.id),
        },
    )
    .await;

    let snapshot = build_audit_snapshot_ref(
        ms_worktree,
        if is_git {
            ms.audit_base_commit_sha.as_deref()
        } else {
            None
        },
        if is_git { None } else { pre_snapshot },
        run.audit_config_version,
    );
    let attempt = ms.audit_attempts.max(1);
    let summary = if l1.passed {
        "Layer 1 passed".to_string()
    } else {
        l1.results
            .iter()
            .filter(|r| r.exit_code != 0 || r.timed_out)
            .map(|r| format!("{}: {}", r.ratchet_id, r.summary))
            .collect::<Vec<_>>()
            .join("; ")
    };

    let now = core.now_utc_ts();
    let verdict = AuditVerdict {
        id: format!("av-{}-{}-a{attempt}-l1", run.id, ms.id),
        run_id: run.id.clone(),
        milestone_scope: ms.id.clone(),
        audit_attempt: attempt,
        layer: AuditLayer::DeterministicRatchet,
        snapshot: snapshot.clone(),
        superseded: false,
        auditor_run_id: None,
        auditor_engine: None,
        approved: l1.passed,
        winner_candidate: None,
        summary: summary.clone(),
        findings: vec![],
        evidence_json: json!({
            "changed_paths": l1.changed_paths,
            "ratchet_results": l1.results,
            "criterion_results": l1.criterion_results,
            "test_modification_flag": l1.test_modification_flag,
        }),
        created_at: now,
    };
    core.store
        .upsert_audit_verdict(verdict)
        .await
        .map_err(err_store)?;
    mirror_audit(core, run, &ms.id, attempt);
    core.emit_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: run.id.clone(),
        milestone_scope: ms.id.clone(),
        layer: AuditLayer::DeterministicRatchet,
        attempt,
        approved: l1.passed,
    });
    Ok((l1.passed, snapshot, l1.test_modification_flag, summary))
}

/// Spawns a clean-context (`resume_session_id = None`), read-only, non-author auditor
/// for L2 (`SpecConformance`) or L3 (`AdversarialAudit`), preferring heterogeneous engines.
#[allow(clippy::too_many_arguments)]
pub async fn spawn_milestone_auditor(
    core: &Arc<DaemonCore>,
    run: &OrchestrationRunRecord,
    project: &Project,
    ms: &MilestoneRecord,
    ms_worktree: &Path,
    layer: AuditLayer,
    attempt: u32,
    exclude_engines: &[EngineKind],
    test_mod_flag: Option<&TestModificationFlag>,
    now: i64,
) -> Result<String, (String, String)> {
    let installed = core.cli_probe.installed_engines();
    let quota = core.last_quota.lock().clone();
    let candidates = EngineRouter::available_candidates(&installed, &quota);
    if candidates.is_empty() {
        return Err(("no_engines".into(), "no healthy engine available for audit".into()));
    }
    let tiering = core.effective_project_tiering(project);
    let diverse: Vec<EngineKind> = candidates
        .iter()
        .copied()
        .filter(|e| !exclude_engines.contains(e))
        .collect();
    let (engine, warning) = if let Some(&eng) = diverse.first() {
        (eng, None)
    } else {
        (
            candidates[0],
            Some(format!("audit_engine_fallback: reused {:?}", candidates[0])),
        )
    };
    let (model, effort) = crate::scheduler::resolve_model_and_effort_pub(
        &tiering,
        swarmoo_core::ModelSlot::Reviewer,
        engine,
    );
    let role = match layer {
        AuditLayer::SpecConformance => WorkerRunRole::SpecAuditor,
        AuditLayer::AdversarialAudit => WorkerRunRole::AdversarialAuditor,
        _ => return Err(("invalid_input".into(), format!("unexpected audit layer {layer:?}"))),
    };
    let guidance = if attempt > 1 {
        "Re-audit attempt: verify prior attempt BLOCKERs are resolved without regressions; approve once prior blockers are fixed and the stated milestone specification and criteria are met (put minor hardening or exotic edge cases under NIT)."
    } else {
        "Evaluate strictly against the stated milestone specification and criteria; reserve BLOCKER for unmet requirements or concrete bugs on specified inputs (put minor hardening or exotic edge cases under NIT)."
    };
    let mut prompt = format!(
        "Clean-room {layer:?} audit for run {} milestone '{}' (attempt {attempt}). Objective: {}\nMilestone: {}\nMilestone specification:\n{}\nConstraints: {:?}\nWrite allowlist: {:?}\nCriteria: {:?}\n{}\nSubmit via orchestration_audit_submit (milestone_scope='{}', layer='{}').",
        run.id,
        ms.id,
        run.objective,
        ms.title,
        ms.description,
        run.constraints,
        ms.write_allowlist,
        ms.criteria,
        guidance,
        ms.id,
        layer.as_str()
    );
    if let Some(flag) = test_mod_flag {
        prompt.push_str(&format!(
            "\n\n[test_modification_flag] Modified test files: {:?}; symbols: {:?}; reasons: {:?}",
            flag.modified_test_files, flag.removed_or_altered_symbols, flag.reasons
        ));
    }
    let worker_run_id = format!("aud-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let task = make_synthetic_task(
        &project.id,
        &format!("{}:ms:{}:audit:{layer:?}", run.id, ms.id),
        &ms.title,
        &prompt,
        &format!("audit:{}:{}", run.id, ms.id),
        vec![],
        vec![],
        &run.id,
        Some(ms.id.clone()),
    );
    let _ = spawn_orchestration_worker(
        core,
        OrchSpawnParams {
            run_id: worker_run_id.clone(),
            orchestration_run_id: run.id.clone(),
            milestone_id: Some(ms.id.clone()),
            milestone_scope: Some(ms.id.clone()),
            audit_attempt: Some(attempt),
            audit_layer: Some(layer),
            generation: Some(run.current_generation),
            handoff_id: None,
            project: project.clone(),
            task,
            role,
            read_only: true,
            engine,
            model,
            effort,
            fallback_warning: warning,
            worktree_path: ms_worktree.to_path_buf(),
            branch: ms.worktree_path.as_ref().map(|_| format!("swarmoo/orch/{}-ms-{}", run.id, ms.id)),
            extra_read_dirs: vec![],
            resume_session_id: None,
            parent_run_id: None,
            attempt,
            prompt,
            timeout: None,
            now,
        },
        |c, _w, _o, _e| async move {
            c.notify_scheduler();
        },
    )
    .await?;
    Ok(worker_run_id)
}

/// Validates and records an L2 (`SpecConformance`) or L3 (`AdversarialAudit`) verdict,
/// checks `AuditSnapshotRef` TOCTOU binding, enforces session/run isolation, and runs the
/// single authoritative `evaluate_milestone_completion` gate.
#[allow(clippy::too_many_arguments)]
pub async fn submit_milestone_audit_verdict(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    milestone_id: &str,
    layer: AuditLayer,
    approved: bool,
    summary: String,
    mut findings: Vec<ReviewFinding>,
) -> Result<AuditVerdict, (String, String)> {
    let CallerPrincipal::Worker(binding) = principal else {
        return Err((
            "untrusted_audit_origin".into(),
            "audit submission requires an assigned auditor worker token".into(),
        ));
    };
    if let Err(err) = validate_audit_verdict(approved, &findings) {
        return Err((err.code().into(), format!("{err:?}")));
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
    let ms = core
        .store
        .get_orchestration_milestone(run_id, milestone_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("milestone not found: {milestone_id}")))?;

    let attempt = binding.audit_attempt.unwrap_or_else(|| ms.audit_attempts.max(1));
    if ms.audit_attempts > 0 && attempt != ms.audit_attempts {
        return Err((
            "untrusted_audit_origin".into(),
            format!(
                "stale audit token attempt {attempt} does not match current milestone attempt {}",
                ms.audit_attempts
            ),
        ));
    }
    if binding.clean_profile_dir.is_none() {
        return Err((
            "untrusted_audit_origin".into(),
            "auditor must run with clean context (resume_session_id = None)".into(),
        ));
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

    // Enforce author & prior-layer run_id and cli_session_id isolation strictly from SQLite.
    let all_workers = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), None, None)
        .map_err(err_store)?;
    let auditor_rec = all_workers
        .iter()
        .find(|w| w.id == binding.worker_run_id)
        .ok_or_else(|| {
            ("untrusted_audit_origin".into(), "auditor worker run missing".into())
        })?;
    let auditor_sid = auditor_rec.cli_session_id.as_deref();

    for w in &all_workers {
        if w.id == binding.worker_run_id {
            continue;
        }
        let is_author = w.milestone_id.as_deref() == Some(milestone_id) && !w.read_only;
        let is_other_layer_auditor = w.milestone_id.as_deref() == Some(milestone_id)
            && w.read_only
            && matches!(w.role, WorkerRunRole::SpecAuditor | WorkerRunRole::AdversarialAuditor);
        if (is_author || is_other_layer_auditor)
            && let Some(sid) = auditor_sid
            && w.cli_session_id.as_deref() == Some(sid)
        {
            return Err((
                "untrusted_audit_origin".into(),
                format!("auditor cli_session_id '{sid}' collides with worker '{}'", w.id),
            ));
        }
    }

    // Bind to Layer 1 AuditSnapshotRef (TOCTOU guard).
    let existing_verdicts = core
        .store
        .list_audit_verdicts(run_id, Some(milestone_id), false)
        .map_err(err_store)?;
    let Some(l1) = existing_verdicts
        .iter()
        .find(|v| v.audit_attempt == attempt && v.layer == AuditLayer::DeterministicRatchet)
        .cloned()
    else {
        return Err((
            "invalid_state_transition".into(),
            "missing Layer 1 snapshot for audit attempt".into(),
        ));
    };

    let ms_wt = ms
        .worktree_path
        .clone()
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let is_git = is_git_project_ready(&project);
    let pre_snap = if is_git {
        None
    } else {
        core.orchestration
            .pre_snapshots
            .lock()
            .get(&format!("ms:{run_id}:{milestone_id}"))
            .cloned()
    };
    let live_digest = compute_unit_diff_digest(
        &ms_wt,
        if is_git { ms.audit_base_commit_sha.as_deref() } else { None },
        pre_snap.as_ref(),
    );
    if live_digest != l1.snapshot.audited_diff_digest
        || run.audit_config_version != l1.snapshot.audit_config_version
    {
        let _ = core
            .store
            .supersede_audit_verdicts(run_id, milestone_id, Some(attempt))
            .await;
        return Err((
            "handoff_validation_failed".into(),
            "milestone tree or audit_config_version drifted; invalidated attempt verdicts".into(),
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
    let active_blockers = count_active_blockers(&findings);
    let verdict = AuditVerdict {
        id: format!("av-{run_id}-{milestone_id}-a{attempt}-{}", layer.as_str()),
        run_id: run_id.to_string(),
        milestone_scope: milestone_id.to_string(),
        audit_attempt: attempt,
        layer,
        snapshot: l1.snapshot.clone(),
        superseded: false,
        auditor_run_id: Some(binding.worker_run_id.clone()),
        auditor_engine: Some(auditor_rec.engine),
        approved: active_blockers == 0,
        winner_candidate: None,
        summary,
        findings,
        evidence_json: json!({ "active_blockers": active_blockers }),
        created_at: core.now_utc_ts(),
    };
    core.store
        .upsert_audit_verdict(verdict.clone())
        .await
        .map_err(err_store)?;
    mirror_audit(core, &run, milestone_id, attempt);
    core.emit_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: run_id.to_string(),
        milestone_scope: milestone_id.to_string(),
        layer,
        attempt,
        approved: verdict.approved,
    });

    evaluate_milestone_completion_with_caller(
        core,
        run_id,
        milestone_id,
        attempt,
        Some(&binding.worker_run_id),
    )
    .await?;
    Ok(verdict)
}

/// Human-only finding adjudication (`Accept`/`Drop`) that ONLY updates finding state and
/// invokes the single authoritative `evaluate_milestone_completion` gate (never writes Completed directly).
#[allow(clippy::too_many_arguments)]
pub async fn adjudicate_finding(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_scope: &str,
    audit_attempt: u32,
    layer: AuditLayer,
    finding_index: usize,
    adjudication: FindingAdjudication,
    note: Option<String>,
) -> Result<AuditVerdict, (String, String)> {
    let run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("orchestration run not found: {run_id}")))?;
    let verdicts = core
        .store
        .list_audit_verdicts(run_id, Some(milestone_scope), false)
        .map_err(err_store)?;
    let mut verdict = verdicts
        .into_iter()
        .find(|v| v.audit_attempt == audit_attempt && v.layer == layer)
        .ok_or_else(|| (
            "not_found".into(),
            format!("audit verdict not found for {milestone_scope} attempt {audit_attempt} {layer:?}"),
        ))?;
    let finding = verdict.findings.get_mut(finding_index).ok_or_else(|| {
        ("not_found".into(), format!("finding index {finding_index} out of bounds"))
    })?;
    finding.adjudication = Some(adjudication);
    finding.adjudication_note = note;
    core.store
        .upsert_audit_verdict(verdict.clone())
        .await
        .map_err(err_store)?;
    mirror_audit(core, &run, milestone_scope, audit_attempt);

    if core
        .store
        .get_orchestration_milestone(run_id, milestone_scope)
        .ok()
        .flatten()
        .is_some()
    {
        evaluate_milestone_completion(core, run_id, milestone_scope, audit_attempt).await?;
    } else if run.strategy == OrchestrationStrategy::Boost || milestone_scope == "__boost__" {
        crate::orchestrator::boost::evaluate_boost_adjudication(core, run_id, audit_attempt)
            .await?;
    } else {
        crate::orchestrator::swarm::evaluate_swarm_task_adjudication(
            core,
            run_id,
            milestone_scope,
            audit_attempt,
        )
        .await?;
    }
    Ok(verdict)
}

/// Single authoritative completion gate for Teamwork/Goal milestones.
/// Promotes a milestone to Git checkpoint + `Completed` ONLY when:
/// 1. Live tree matches the attempt's `AuditSnapshotRef`,
/// 2. Layer 1 passed 100% on that snapshot,
/// 3. EVERY layer in `required_audit_layers` has a non-superseded verdict on that snapshot
///    whose effective status passes (`approved` OR all `BLOCKER`s dropped), and
/// 4. Total active `BLOCKER`s across all required layers equals `0`.
pub async fn evaluate_milestone_completion(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_id: &str,
    attempt: u32,
) -> Result<MilestoneStatus, (String, String)> {
    evaluate_milestone_completion_with_caller(core, run_id, milestone_id, attempt, None).await
}

async fn evaluate_milestone_completion_with_caller(
    core: &Arc<DaemonCore>,
    run_id: &str,
    milestone_id: &str,
    attempt: u32,
    caller_worker_id: Option<&str>,
) -> Result<MilestoneStatus, (String, String)> {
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
    let mut ms = core
        .store
        .get_orchestration_milestone(run_id, milestone_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("milestone not found: {milestone_id}")))?;

    let verdicts: Vec<AuditVerdict> = core
        .store
        .list_audit_verdicts(run_id, Some(milestone_id), false)
        .map_err(err_store)?
        .into_iter()
        .filter(|v| v.audit_attempt == attempt)
        .collect();
    let Some(l1) = verdicts
        .iter()
        .find(|v| v.layer == AuditLayer::DeterministicRatchet)
    else {
        return Ok(ms.status);
    };

    // 1. TOCTOU snapshot verification (both Git and non-Git).
    let is_git = is_git_project_ready(&project);
    let ms_wt = ms
        .worktree_path
        .clone()
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let pre_snap = if is_git {
        None
    } else {
        core.orchestration
            .pre_snapshots
            .lock()
            .get(&format!("ms:{run_id}:{milestone_id}"))
            .cloned()
    };
    let live_digest = compute_unit_diff_digest(
        &ms_wt,
        if is_git { ms.audit_base_commit_sha.as_deref() } else { None },
        pre_snap.as_ref(),
    );
    if live_digest != l1.snapshot.audited_diff_digest
        || run.audit_config_version != l1.snapshot.audit_config_version
    {
        cancel_sibling_auditors(core, run_id, milestone_id, caller_worker_id).await;
        let _ = core
            .store
            .supersede_audit_verdicts(run_id, milestone_id, Some(attempt))
            .await;
        let lease_task = format!("{}:ms:{}", run.id, ms.id);
        core.scheduler.leases.lock().release_for_task(&lease_task);
        let _ = core.store.release_scope_lease(&lease_task).await;
        let now = core.now_utc_ts();
        ms.status = MilestoneStatus::Pending;
        ms.updated_at = now;
        let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
        if run.status == OrchestrationRunStatus::Auditing {
            run.status = OrchestrationRunStatus::Running;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
        }
        core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
            run_id: run_id.to_string(),
            milestone: ms.clone(),
        });
        if let Ok(d) = get_run(core, run_id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
        }
        core.notify_scheduler();
        return Ok(ms.status);
    }

    // 2. Check every required layer for pass / rejection / missing.
    let mut missing_layer = false;
    let mut rejected = !l1.approved;
    let mut total_active_blockers = 0usize;
    for &req_layer in &ms.required_audit_layers {
        let Some(v) = verdicts
            .iter()
            .find(|v| v.layer == req_layer && v.snapshot == l1.snapshot)
        else {
            missing_layer = true;
            continue;
        };
        let active = count_active_blockers(&v.findings);
        total_active_blockers += active;
        if req_layer == AuditLayer::DeterministicRatchet {
            if !v.approved {
                rejected = true;
            }
        } else if !v.approved && active > 0 {
            rejected = true;
        }
    }

    let now = core.now_utc_ts();
    if rejected || total_active_blockers > 0 {
        // Cancel and reap any sibling L2/L3 auditor before transitioning so rework cannot
        // mutate `ms_wt` while a sibling auditor is still reading it.
        cancel_sibling_auditors(core, run_id, milestone_id, caller_worker_id).await;
        let lease_task = format!("{}:ms:{}", run.id, ms.id);
        core.scheduler.leases.lock().release_for_task(&lease_task);
        let _ = core.store.release_scope_lease(&lease_task).await;

        if attempt >= run.config.max_audit_attempts {
            ms.status = MilestoneStatus::Escalated;
            ms.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            run.status = OrchestrationRunStatus::Escalated;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
            post_orch_inbox(
                core,
                &run.project_id,
                InboxCategory::Blocker,
                json!({
                    "kind": "milestone_audit_escalated",
                    "run_id": run.id,
                    "milestone_id": ms.id,
                    "audit_attempts": attempt,
                }),
            )
            .await;
        } else {
            ms.status = MilestoneStatus::BlockedByAudit;
            ms.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
            run.status = OrchestrationRunStatus::Running;
            run.updated_at = now;
            let _ = core.store.upsert_orchestration_run(run.clone()).await;
        }
        core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
            run_id: run_id.to_string(),
            milestone: ms.clone(),
        });
        if let Ok(d) = get_run(core, run_id) {
            core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
        }
        core.notify_scheduler();
        return Ok(ms.status);
    }

    if missing_layer {
        return Ok(ms.status);
    }

    // 3. All required layers passed on current snapshot -> merge into orch-<run_id>, checkpoint, complete!
    let mut checkpoint_sha: Option<String> = None;
    let mut merged_child_to_teardown: Option<std::path::PathBuf> = None;
    if is_git {
        let base_sha = run
            .base_commit_sha
            .clone()
            .unwrap_or_else(|| "HEAD".to_string());
        let int_handle = core
            .worktrees
            .ensure_orchestration_worktree(
                &project.id,
                &run.id,
                &project.primary_repo_path,
                &base_sha,
            )
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        if ms_wt != int_handle.path && ms_wt.exists() {
            let child_head = commit_if_dirty_child(&ms_wt, &format!("{}-{}", run.id, ms.id))?;
            let ms_branch = swarmoo_worktree::orchestration_milestone_branch(&run.id, &ms.id);
            let merge_err = match core.worktrees.merge_into_worktree(
                &int_handle.path,
                &project.primary_repo_path,
                &ms_branch,
                &format!("swarmoo({}): complete milestone {}", run.id, ms.id),
            ) {
                Ok(_) => {
                    // Verify child commit is genuinely contained in integration HEAD.
                    let contained = run_git(
                        Some(&int_handle.path),
                        &["merge-base", "--is-ancestor", &child_head, "HEAD"],
                    )
                    .is_ok();
                    if contained {
                        None
                    } else {
                        Some(format!(
                            "merged integration HEAD does not contain milestone commit {child_head}"
                        ))
                    }
                }
                Err(e) => Some(e.to_string()),
            };
            if let Some(err_msg) = merge_err {
                // Preserve child worktree on conflict — NEVER checkpoint or mark Completed!
                cancel_sibling_auditors(core, run_id, milestone_id, caller_worker_id).await;
                let lease_task = format!("{}:ms:{}", run.id, ms.id);
                core.scheduler.leases.lock().release_for_task(&lease_task);
                let _ = core.store.release_scope_lease(&lease_task).await;
                let mut cursor = run.paused_cursor_json.clone().unwrap_or_else(|| json!({}));
                cursor["merge_conflict"] = json!({
                    "milestone_id": ms.id,
                    "error": err_msg,
                });
                run.paused_cursor_json = Some(cursor);
                if attempt >= run.config.max_audit_attempts {
                    ms.status = MilestoneStatus::Escalated;
                    run.status = OrchestrationRunStatus::Escalated;
                    post_orch_inbox(
                        core,
                        &run.project_id,
                        InboxCategory::Blocker,
                        json!({
                            "kind": "milestone_merge_conflict",
                            "run_id": run.id,
                            "milestone_id": ms.id,
                            "error": err_msg,
                        }),
                    )
                    .await;
                } else {
                    ms.status = MilestoneStatus::BlockedByAudit;
                    run.status = OrchestrationRunStatus::Running;
                }
                ms.updated_at = now;
                run.updated_at = now;
                let _ = core.store.upsert_orchestration_milestone(ms.clone()).await;
                let _ = core.store.upsert_orchestration_run(run.clone()).await;
                core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                    run_id: run_id.to_string(),
                    milestone: ms.clone(),
                });
                if let Ok(d) = get_run(core, run_id) {
                    core.emit_event(IpcEvent::OrchestrationUpdated(d.summary));
                }
                core.notify_scheduler();
                return Ok(ms.status);
            }
            merged_child_to_teardown = Some(ms_wt.clone());
        } else {
            let _ = commit_if_dirty_child(&int_handle.path, &format!("{}-{}", run.id, ms.id));
        }
        let sha = core
            .worktrees
            .commit_checkpoint(
                &int_handle.path,
                &project.primary_repo_path,
                &CheckpointTrailer {
                    run_id: run.id.clone(),
                    milestone_id: ms.id.clone(),
                    attempt,
                    diff_digest: l1.snapshot.audited_diff_digest.clone(),
                },
                &format!("swarmoo({}): checkpoint milestone {}", run.id, ms.id),
            )
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        if let Some(child_path) = merged_child_to_teardown {
            let _ = core
                .worktrees
                .teardown(&project.primary_repo_path, &child_path, true);
        }
        checkpoint_sha = Some(sha.clone());
        run.best_verified_commit_sha = Some(sha);
        let _ = core.store.upsert_orchestration_run(run.clone()).await;
    }

    let mut final_l1 = l1.clone();
    final_l1.approved = true;
    core.store
        .record_audit_verdict_and_update_milestone(
            final_l1,
            &ms.id,
            MilestoneStatus::Completed,
            Some(attempt),
            checkpoint_sha,
            now,
        )
        .await
        .map_err(err_store)?;
    ms.status = MilestoneStatus::Completed;
    ms.updated_at = now;
    core.scheduler
        .leases
        .lock()
        .release_for_task(&format!("{}:ms:{}", run.id, ms.id));
    let _ = core
        .store
        .release_scope_lease(&format!("{}:ms:{}", run.id, ms.id))
        .await;
    core.orchestration
        .pre_snapshots
        .lock()
        .remove(&format!("ms:{}:{}", run.id, ms.id));
    core.orchestration
        .boost_runtime
        .lock()
        .remove(&format!("{}:ms:{}", run.id, ms.id));
    core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
        run_id: run_id.to_string(),
        milestone: ms.clone(),
    });

    // Unlock downstream Blocked milestones whose deps are all Completed.
    let all_ms = core
        .store
        .list_orchestration_milestones(run_id)
        .map_err(err_store)?;
    let completed_ids: std::collections::HashSet<&str> = all_ms
        .iter()
        .filter(|m| m.status == MilestoneStatus::Completed)
        .map(|m| m.id.as_str())
        .collect();
    for mut cand in all_ms.iter().cloned() {
        if cand.status == MilestoneStatus::Blocked
            && cand.deps.iter().all(|d| completed_ids.contains(d.as_str()))
        {
            cand.status = MilestoneStatus::Pending;
            cand.updated_at = now;
            let _ = core.store.upsert_orchestration_milestone(cand.clone()).await;
            core.emit_event(IpcEvent::OrchestrationMilestoneUpdated {
                run_id: run_id.to_string(),
                milestone: cand,
            });
        }
    }

    let remaining = all_ms
        .iter()
        .any(|m| !matches!(m.status, MilestoneStatus::Completed | MilestoneStatus::Cancelled));
    if remaining {
        let _ = rotate_generation(core, run_id, "milestone_complete", true).await;
    } else {
        crate::orchestrator::teamwork::complete_teamwork_run(core, &mut run, &project).await;
    }
    Ok(MilestoneStatus::Completed)
}

async fn cancel_sibling_auditors(
    core: &DaemonCore,
    run_id: &str,
    milestone_id: &str,
    caller_worker_id: Option<&str>,
) {
    let active = core
        .store
        .list_worker_runs_filtered(None, None, Some(run_id), Some(WorkerRunStatus::Running), None)
        .unwrap_or_default();
    let siblings: Vec<String> = active
        .into_iter()
        .filter(|w| {
            w.milestone_id.as_deref() == Some(milestone_id)
                && w.read_only
                && caller_worker_id.is_none_or(|cid| cid != w.id)
        })
        .map(|w| w.id)
        .collect();
    for wid in &siblings {
        core.scheduler.request_cancel(wid);
    }
    for wid in &siblings {
        let _ = crate::orchestrator::cancel_and_confirm_reap(core, wid).await;
    }
}

pub fn count_active_blockers(findings: &[ReviewFinding]) -> usize {
    findings
        .iter()
        .filter(|f| {
            f.severity == ReviewSeverity::Blocker
                && f.adjudication != Some(FindingAdjudication::Drop)
        })
        .count()
}
