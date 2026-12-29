use std::collections::BTreeSet;
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use swarmoo_core::{
    BlackboardTask, ReviewReport, RiskLane, ScopeLeaseRecord, TaskStatus, WorkerRunRecord,
    WorkerRunStatus,
};

use crate::codec::{enum_to_str, str_to_enum};
use crate::error::{Result, StoreError};

pub(crate) const TASK_COLS: &str = "id, project_id, swarm_id, title, description, deps_json, \
    lane, execution_mode, scope, write_allowlist_json, scenarios_json, prompt_override, \
    skill_ops_json, ratchets_json, spec_key, race_engines_json, active_run_ids_json, \
    winner_run_id, resolved_bundle_hash, assignee_bot_id, branch, status, pow_status, \
    pow_evidence_json, review_rounds, ratchet_attempts, review_reports_json, \
    orchestration_run_id, milestone_id, local_task_id, criteria_json";

const RUN_COLS: &str = "id, project_id, task_id, parent_run_id, attempt, role, engine, model, \
    effort, cli_session_id, worktree_path, branch, bundle_hash, read_only, status, exit_code, \
    input_tokens, output_tokens, fallback_warning, error_summary, started_at, finished_at, \
    orchestration_run_id, milestone_id, generation";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub failed_runs: usize,
    pub released_leases: usize,
    pub reset_tasks: usize,
}

pub(crate) fn upsert_task(tx: &Transaction<'_>, t: &BlackboardTask) -> Result<()> {
    tx.execute(
        "INSERT INTO blackboard_tasks (
            id, project_id, swarm_id, title, description, deps_json,
            lane, execution_mode, scope, write_allowlist_json, scenarios_json, prompt_override,
            skill_ops_json, ratchets_json, spec_key, race_engines_json, active_run_ids_json,
            winner_run_id, resolved_bundle_hash, assignee_bot_id, branch, status, pow_status,
            pow_evidence_json, review_rounds, ratchet_attempts, review_reports_json,
            orchestration_run_id, milestone_id, local_task_id, criteria_json
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, ?21, ?22, ?23,
            ?24, ?25, ?26, ?27,
            ?28, ?29, ?30, ?31
        )
        ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            swarm_id = excluded.swarm_id,
            title = excluded.title,
            description = excluded.description,
            deps_json = excluded.deps_json,
            lane = excluded.lane,
            execution_mode = excluded.execution_mode,
            scope = excluded.scope,
            write_allowlist_json = excluded.write_allowlist_json,
            scenarios_json = excluded.scenarios_json,
            prompt_override = excluded.prompt_override,
            skill_ops_json = excluded.skill_ops_json,
            ratchets_json = excluded.ratchets_json,
            spec_key = excluded.spec_key,
            race_engines_json = excluded.race_engines_json,
            active_run_ids_json = excluded.active_run_ids_json,
            winner_run_id = excluded.winner_run_id,
            resolved_bundle_hash = excluded.resolved_bundle_hash,
            assignee_bot_id = excluded.assignee_bot_id,
            branch = excluded.branch,
            status = excluded.status,
            pow_status = excluded.pow_status,
            pow_evidence_json = excluded.pow_evidence_json,
            review_rounds = excluded.review_rounds,
            ratchet_attempts = excluded.ratchet_attempts,
            review_reports_json = excluded.review_reports_json,
            orchestration_run_id = excluded.orchestration_run_id,
            milestone_id = excluded.milestone_id,
            local_task_id = excluded.local_task_id,
            criteria_json = excluded.criteria_json",
        params![
            t.id,
            t.project_id,
            t.swarm_id,
            t.title,
            t.description,
            serde_json::to_string(&t.deps)?,
            enum_to_str(&t.lane)?,
            enum_to_str(&t.execution_mode)?,
            t.scope,
            serde_json::to_string(&t.write_allowlist)?,
            serde_json::to_string(&t.scenarios)?,
            t.prompt_override,
            serde_json::to_string(&t.skill_ops)?,
            serde_json::to_string(&t.ratchets)?,
            t.spec_key,
            serde_json::to_string(&t.race_engines)?,
            serde_json::to_string(&t.active_run_ids)?,
            t.winner_run_id,
            t.resolved_bundle_hash,
            t.assignee_bot_id,
            t.branch,
            enum_to_str(&t.status)?,
            t.pow_status,
            t.pow_evidence_json,
            i64::from(t.review_rounds),
            i64::from(t.ratchet_attempts),
            serde_json::to_string(&t.review_reports)?,
            t.orchestration_run_id,
            t.milestone_id,
            t.local_task_id,
            serde_json::to_string(&t.criteria)?,
        ],
    )?;
    Ok(())
}

pub(crate) fn update_task_progress(
    tx: &Transaction<'_>,
    task_id: &str,
    status: TaskStatus,
    review_rounds: u32,
    ratchet_attempts: u32,
    review_reports: &[ReviewReport],
    winner_run_id: Option<&str>,
) -> Result<()> {
    let changed = tx.execute(
        "UPDATE blackboard_tasks
         SET status = ?1,
             review_rounds = ?2,
             ratchet_attempts = ?3,
             review_reports_json = ?4,
             winner_run_id = ?5
         WHERE id = ?6",
        params![
            enum_to_str(&status)?,
            i64::from(review_rounds),
            i64::from(ratchet_attempts),
            serde_json::to_string(review_reports)?,
            winner_run_id,
            task_id,
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("task:{task_id}")));
    }
    Ok(())
}

pub(crate) fn get_task(conn: &Connection, id: &str) -> Result<Option<BlackboardTask>> {
    conn.query_row(
        &format!("SELECT {TASK_COLS} FROM blackboard_tasks WHERE id = ?1"),
        params![id],
        row_to_task,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_tasks_filtered(
    conn: &Connection,
    project_id: Option<&str>,
    status: Option<TaskStatus>,
    lane: Option<RiskLane>,
    task_id: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<BlackboardTask>> {
    let status_str = status.map(|s| enum_to_str(&s)).transpose()?;
    let lane_str = lane.map(|l| enum_to_str(&l)).transpose()?;
    let limit_i64 = limit.map(|l| l as i64);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {TASK_COLS}
         FROM blackboard_tasks
         WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR status = ?2)
           AND (?3 IS NULL OR lane = ?3)
           AND (?4 IS NULL OR id = ?4)
         ORDER BY CASE WHEN status = 'done' THEN 1 ELSE 0 END ASC, rowid DESC
         LIMIT COALESCE(?5, -1)"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(
        params![project_id, status_str, lane_str, task_id, limit_i64],
        row_to_task,
    )? {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn row_to_task(r: &Row<'_>) -> rusqlite::Result<Result<BlackboardTask>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let swarm_id: Option<String> = r.get(2)?;
    let title: String = r.get(3)?;
    let description: String = r.get(4)?;
    let deps_json: String = r.get(5)?;
    let lane: String = r.get(6)?;
    let execution_mode: String = r.get(7)?;
    let scope: String = r.get(8)?;
    let write_allowlist_json: String = r.get(9)?;
    let scenarios_json: String = r.get(10)?;
    let prompt_override: Option<String> = r.get(11)?;
    let skill_ops_json: String = r.get(12)?;
    let ratchets_json: String = r.get(13)?;
    let spec_key: Option<String> = r.get(14)?;
    let race_engines_json: String = r.get(15)?;
    let active_run_ids_json: String = r.get(16)?;
    let winner_run_id: Option<String> = r.get(17)?;
    let resolved_bundle_hash: Option<String> = r.get(18)?;
    let assignee_bot_id: Option<String> = r.get(19)?;
    let branch: Option<String> = r.get(20)?;
    let status: String = r.get(21)?;
    let pow_status: Option<String> = r.get(22)?;
    let pow_evidence_json: Option<String> = r.get(23)?;
    let review_rounds: i64 = r.get(24)?;
    let ratchet_attempts: i64 = r.get(25)?;
    let review_reports_json: String = r.get(26)?;
    let orchestration_run_id: Option<String> = r.get(27)?;
    let milestone_id: Option<String> = r.get(28)?;
    let local_task_id: Option<String> = r.get(29)?;
    let criteria_json: String = r.get(30)?;
    Ok((|| {
        Ok(BlackboardTask {
            id,
            project_id,
            swarm_id,
            title,
            description,
            deps: serde_json::from_str(&deps_json)?,
            lane: str_to_enum(&lane)?,
            execution_mode: str_to_enum(&execution_mode)?,
            scope,
            write_allowlist: serde_json::from_str(&write_allowlist_json)?,
            scenarios: serde_json::from_str(&scenarios_json)?,
            prompt_override,
            skill_ops: serde_json::from_str(&skill_ops_json)?,
            ratchets: serde_json::from_str(&ratchets_json)?,
            spec_key,
            race_engines: serde_json::from_str(&race_engines_json)?,
            active_run_ids: serde_json::from_str(&active_run_ids_json)?,
            winner_run_id,
            resolved_bundle_hash,
            assignee_bot_id,
            branch,
            status: str_to_enum(&status)?,
            pow_status,
            pow_evidence_json,
            review_rounds: review_rounds.max(0) as u32,
            ratchet_attempts: ratchet_attempts.max(0) as u32,
            review_reports: serde_json::from_str(&review_reports_json)?,
            orchestration_run_id,
            milestone_id,
            local_task_id,
            criteria: serde_json::from_str(&criteria_json)?,
        })
    })())
}

pub(crate) fn list_tasks_by_orchestration(
    conn: &Connection,
    orchestration_run_id: &str,
    milestone_id: Option<&str>,
) -> Result<Vec<BlackboardTask>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {TASK_COLS}
         FROM blackboard_tasks
         WHERE orchestration_run_id = ?1
           AND (?2 IS NULL OR milestone_id = ?2)
         ORDER BY rowid ASC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![orchestration_run_id, milestone_id], row_to_task)? {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn upsert_worker_run(tx: &Transaction<'_>, r: &WorkerRunRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO worker_runs (
            id, project_id, task_id, parent_run_id, attempt, role, engine, model,
            effort, cli_session_id, worktree_path, branch, bundle_hash, read_only,
            status, exit_code, input_tokens, output_tokens, fallback_warning,
            error_summary, started_at, finished_at,
            orchestration_run_id, milestone_id, generation
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19,
            ?20, ?21, ?22,
            ?23, ?24, ?25
        )
        ON CONFLICT(id) DO UPDATE SET
            cli_session_id = excluded.cli_session_id,
            status = excluded.status,
            exit_code = excluded.exit_code,
            input_tokens = excluded.input_tokens,
            output_tokens = excluded.output_tokens,
            fallback_warning = excluded.fallback_warning,
            error_summary = excluded.error_summary,
            finished_at = excluded.finished_at",
        params![
            r.id,
            r.project_id,
            r.task_id,
            r.parent_run_id,
            i64::from(r.attempt),
            enum_to_str(&r.role)?,
            enum_to_str(&r.engine)?,
            r.model,
            r.effort,
            r.cli_session_id,
            r.worktree_path.to_string_lossy().as_ref(),
            r.branch,
            r.bundle_hash,
            i64::from(r.read_only),
            enum_to_str(&r.status)?,
            r.exit_code.map(i64::from),
            r.input_tokens as i64,
            r.output_tokens as i64,
            r.fallback_warning,
            r.error_summary,
            r.started_at,
            r.finished_at,
            r.orchestration_run_id,
            r.milestone_id,
            r.generation.map(i64::from),
        ],
    )?;
    Ok(())
}

pub(crate) fn get_worker_run(conn: &Connection, run_id: &str) -> Result<Option<WorkerRunRecord>> {
    conn.query_row(
        &format!("SELECT {RUN_COLS} FROM worker_runs WHERE id = ?1"),
        params![run_id],
        row_to_worker_run,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_worker_runs_filtered(
    conn: &Connection,
    project_id: Option<&str>,
    task_id: Option<&str>,
    orchestration_run_id: Option<&str>,
    status: Option<WorkerRunStatus>,
    limit: Option<usize>,
) -> Result<Vec<WorkerRunRecord>> {
    let status_str = status.map(|s| enum_to_str(&s)).transpose()?;
    let limit_i64 = limit.map(|l| l as i64);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {RUN_COLS}
         FROM worker_runs
         WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR task_id = ?2)
           AND (?3 IS NULL OR orchestration_run_id = ?3)
           AND (?4 IS NULL OR status = ?4)
         ORDER BY started_at DESC, rowid DESC
         LIMIT COALESCE(?5, -1)"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(
        params![project_id, task_id, orchestration_run_id, status_str, limit_i64],
        row_to_worker_run,
    )? {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_worker_run(r: &Row<'_>) -> rusqlite::Result<Result<WorkerRunRecord>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let task_id: String = r.get(2)?;
    let parent_run_id: Option<String> = r.get(3)?;
    let attempt: i64 = r.get(4)?;
    let role: String = r.get(5)?;
    let engine: String = r.get(6)?;
    let model: Option<String> = r.get(7)?;
    let effort: Option<String> = r.get(8)?;
    let cli_session_id: Option<String> = r.get(9)?;
    let worktree_path: String = r.get(10)?;
    let branch: Option<String> = r.get(11)?;
    let bundle_hash: String = r.get(12)?;
    let read_only: i64 = r.get(13)?;
    let status: String = r.get(14)?;
    let exit_code: Option<i64> = r.get(15)?;
    let input_tokens: i64 = r.get(16)?;
    let output_tokens: i64 = r.get(17)?;
    let fallback_warning: Option<String> = r.get(18)?;
    let error_summary: Option<String> = r.get(19)?;
    let started_at: i64 = r.get(20)?;
    let finished_at: Option<i64> = r.get(21)?;
    let orchestration_run_id: Option<String> = r.get(22)?;
    let milestone_id: Option<String> = r.get(23)?;
    let generation: Option<i64> = r.get(24)?;
    Ok((|| {
        Ok(WorkerRunRecord {
            id,
            project_id,
            task_id,
            parent_run_id,
            attempt: attempt.max(0) as u32,
            role: str_to_enum(&role)?,
            engine: str_to_enum(&engine)?,
            model,
            effort,
            cli_session_id,
            worktree_path: PathBuf::from(worktree_path),
            branch,
            bundle_hash,
            read_only: read_only != 0,
            status: str_to_enum(&status)?,
            exit_code: exit_code.map(|c| c as i32),
            input_tokens: input_tokens.max(0) as u64,
            output_tokens: output_tokens.max(0) as u64,
            fallback_warning,
            error_summary,
            started_at,
            finished_at,
            orchestration_run_id,
            milestone_id,
            generation: generation.map(|g| g.max(0) as u32),
        })
    })())
}

pub(crate) fn acquire_scope_lease(tx: &Transaction<'_>, lease: &ScopeLeaseRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO scope_leases (
            lease_id, project_id, task_id, holder_run_id, scope, write_allowlist_json, acquired_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(task_id) DO UPDATE SET
            lease_id = excluded.lease_id,
            holder_run_id = excluded.holder_run_id,
            scope = excluded.scope,
            write_allowlist_json = excluded.write_allowlist_json,
            acquired_at = excluded.acquired_at",
        params![
            lease.lease_id,
            lease.project_id,
            lease.task_id,
            lease.holder_run_id,
            lease.scope,
            serde_json::to_string(&lease.write_allowlist)?,
            lease.acquired_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn release_scope_lease(tx: &Transaction<'_>, task_id: &str) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM scope_leases WHERE task_id = ?1",
        params![task_id],
    )?)
}

pub(crate) fn get_scope_lease_by_task(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<ScopeLeaseRecord>> {
    conn.query_row(
        "SELECT lease_id, project_id, task_id, holder_run_id, scope, write_allowlist_json, acquired_at
         FROM scope_leases WHERE task_id = ?1",
        params![task_id],
        row_to_scope_lease,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn delete_task(tx: &Transaction<'_>, task_id: &str) -> Result<usize> {
    let _ = tx.execute(
        "DELETE FROM scope_leases WHERE task_id = ?1",
        params![task_id],
    )?;
    let changed = tx.execute(
        "DELETE FROM blackboard_tasks WHERE id = ?1",
        params![task_id],
    )?;
    Ok(changed)
}

pub(crate) fn list_scope_leases(
    conn: &Connection,
    project_id: Option<&str>,
) -> Result<Vec<ScopeLeaseRecord>> {
    let mut out = Vec::new();
    if let Some(pid) = project_id {
        let mut stmt = conn.prepare_cached(
            "SELECT lease_id, project_id, task_id, holder_run_id, scope, write_allowlist_json, acquired_at
             FROM scope_leases WHERE project_id = ?1 ORDER BY acquired_at ASC",
        )?;
        for row in stmt.query_map(params![pid], row_to_scope_lease)? {
            out.push(row??);
        }
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT lease_id, project_id, task_id, holder_run_id, scope, write_allowlist_json, acquired_at
             FROM scope_leases ORDER BY acquired_at ASC",
        )?;
        for row in stmt.query_map([], row_to_scope_lease)? {
            out.push(row??);
        }
    }
    Ok(out)
}

fn row_to_scope_lease(r: &Row<'_>) -> rusqlite::Result<Result<ScopeLeaseRecord>> {
    let lease_id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let task_id: String = r.get(2)?;
    let holder_run_id: String = r.get(3)?;
    let scope: String = r.get(4)?;
    let write_allowlist_json: String = r.get(5)?;
    let acquired_at: i64 = r.get(6)?;
    Ok((|| {
        Ok(ScopeLeaseRecord {
            lease_id,
            project_id,
            task_id,
            holder_run_id,
            scope,
            write_allowlist: serde_json::from_str(&write_allowlist_json)?,
            acquired_at,
        })
    })())
}

/// Reconciles interrupted state after a daemon restart:
/// - Marks any `queued` / `running` worker runs as `failed` (`daemon_restarted`),
///   preserving `cli_session_id` for optional resume.
/// - Releases all orphaned `scope_leases`.
/// - Resets affected / in-flight tasks back to `pending` with empty `active_run_ids`.
pub(crate) fn reconcile_crashed_runs_and_leases(
    tx: &Transaction<'_>,
    finished_at: i64,
) -> Result<ReconcileReport> {
    let mut task_ids: BTreeSet<String> = BTreeSet::new();

    // Skip rows owned by non-terminal orchestration_runs so OrchestrationEngine::reconcile_on_boot
    // performs fine-grained phase recovery and lease hydration cleanly.
    {
        let mut stmt = tx.prepare(
            "SELECT task_id FROM worker_runs
             WHERE status IN ('queued', 'running')
               AND NOT EXISTS (
                   SELECT 1 FROM orchestration_runs r
                   WHERE r.id = worker_runs.orchestration_run_id
                     AND r.status NOT IN ('completed', 'cancelled')
               )",
        )?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            task_ids.insert(row?);
        }
    }
    let failed_runs = tx.execute(
        "UPDATE worker_runs
         SET status = 'failed', error_summary = 'daemon_restarted', finished_at = ?1
         WHERE status IN ('queued', 'running')
           AND NOT EXISTS (
               SELECT 1 FROM orchestration_runs r
               WHERE r.id = worker_runs.orchestration_run_id
                 AND r.status NOT IN ('completed', 'cancelled')
           )",
        params![finished_at],
    )?;

    {
        let mut stmt = tx.prepare(
            "SELECT id FROM blackboard_tasks
             WHERE status IN ('in_progress', 'ratcheting', 'reviewing', 'race_judging')
               AND NOT EXISTS (
                   SELECT 1 FROM orchestration_runs r
                   WHERE r.id = blackboard_tasks.orchestration_run_id
                     AND r.status NOT IN ('completed', 'cancelled')
               )",
        )?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            task_ids.insert(row?);
        }
    }

    let mut reset_tasks = 0usize;
    for task_id in task_ids {
        let changed = tx.execute(
            "UPDATE blackboard_tasks
             SET status = 'pending', active_run_ids_json = '[]'
             WHERE id = ?1
               AND status NOT IN ('done', 'escalated', 'blocked')
               AND NOT EXISTS (
                   SELECT 1 FROM orchestration_runs r
                   WHERE r.id = blackboard_tasks.orchestration_run_id
                     AND r.status NOT IN ('completed', 'cancelled')
               )",
            params![task_id],
        )?;
        reset_tasks += changed;
    }

    // Retain leases for ReadyForReview/Rework tasks AND any non-terminal orchestration run
    // (task-backed or `<run_id>:` milestone/boost leases); release all others.
    let released_leases = tx.execute(
        "DELETE FROM scope_leases
         WHERE task_id NOT IN (
             SELECT id FROM blackboard_tasks WHERE status IN ('ready_for_review', 'rework')
         )
         AND task_id NOT IN (
             SELECT t.id
             FROM blackboard_tasks t
             JOIN orchestration_runs r ON r.id = t.orchestration_run_id
             WHERE r.status NOT IN ('completed', 'cancelled')
         )
         AND NOT EXISTS (
             SELECT 1 FROM orchestration_runs r
             WHERE r.status NOT IN ('completed', 'cancelled')
               AND (
                   scope_leases.task_id = r.id
                   OR substr(scope_leases.task_id, 1, length(r.id) + 1) = r.id || ':'
               )
         )",
        [],
    )?;

    Ok(ReconcileReport {
        failed_runs,
        released_leases,
        reset_tasks,
    })
}
