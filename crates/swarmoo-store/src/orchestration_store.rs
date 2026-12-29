use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, DistillerStatus, GenerationHandoff, HandoffKind,
    InboxItem, InboxStatus, LandingStatus, MilestoneRecord, MilestoneStatus, OrchestrationConfig,
    OrchestrationGenerationRecord, OrchestrationRunDetail, OrchestrationRunStatus,
    OrchestrationRunSummary, OrchestrationStrategy, PauseReason, ProposedRatchet,
    ProposedRatchetStatus, StopReason, SwarmBusAck, SwarmBusMessage, SwarmStallRecord,
};

use crate::codec::{enum_to_str, opt_enum_to_str, opt_str_to_enum, str_to_enum};
use crate::error::{Result, StoreError};
use crate::{scheduler_store, writer};

const RUN_ROW_COLS: &str = "id, project_id, strategy, entry_alias, objective, constraints_json, \
    status, paused_from_status, paused_cursor_json, pause_reason_json, stop_reason, \
    audit_config_version, config_json, branch, base_commit_sha, best_verified_commit_sha, \
    landing_status_json, current_round, current_generation, consecutive_plateau_rounds, \
    last_diff_digest, total_input_tokens, total_output_tokens, created_at, updated_at, finished_at";

const MS_COLS: &str = "run_id, id, seq_order, title, description, deps_json, execution_mode, \
    scope, write_allowlist_json, protected_paths_json, allow_test_modification, \
    required_audit_layers_json, criteria_json, ratchet_ids_json, status, audit_attempts, \
    audit_base_commit_sha, checkpoint_commit_sha, worktree_path, updated_at";

const GEN_COLS: &str = "run_id, generation, milestone_id, trigger_reason, turns_executed, \
    no_progress_streak, input_tokens, output_tokens, started_at, ended_at";

const HANDOFF_COLS: &str = "id, run_id, generation_from, generation_to, handoff_kind, \
    format_version, deterministic_truth_json, truth_sha256, distilled_json, \
    distiller_status, created_at";

const VERDICT_COLS: &str = "id, run_id, milestone_scope, audit_attempt, layer, \
    audited_diff_digest, audited_base_commit_sha, audit_config_version, superseded, \
    auditor_run_id, auditor_engine, approved, winner_candidate, summary, findings_json, \
    evidence_json, created_at";

const RATCHET_COLS: &str = "id, run_id, milestone_id, proposed_by_run_id, ratchet_json, \
    rationale, status, inbox_item_id, resolved_by, resolved_at, created_at";

const STALL_COLS: &str = "fingerprint, run_id, stall_kind, target_id, trigger_ref, \
    nudge_count, last_nudged_at, escalated";

const BUS_COLS: &str = "run_id, seq, channel, sender_id, kind, content, mentions_json, \
    reply_to_seq, requires_ack, created_at";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrationRunRecord {
    pub id: String,
    pub project_id: String,
    pub strategy: OrchestrationStrategy,
    pub entry_alias: Option<String>,
    pub objective: String,
    pub constraints: Vec<String>,
    pub status: OrchestrationRunStatus,
    pub paused_from_status: Option<OrchestrationRunStatus>,
    pub paused_cursor_json: Option<serde_json::Value>,
    pub pause_reason: Option<PauseReason>,
    pub stop_reason: Option<StopReason>,
    pub audit_config_version: u32,
    pub config: OrchestrationConfig,
    pub branch: Option<String>,
    pub base_commit_sha: Option<String>,
    pub best_verified_commit_sha: Option<String>,
    pub landing_status: Option<LandingStatus>,
    pub current_round: u32,
    pub current_generation: u32,
    pub consecutive_plateau_rounds: u32,
    pub last_diff_digest: Option<String>,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
}

impl OrchestrationRunRecord {
    fn to_summary(&self, milestones_completed: u32, milestones_total: u32) -> OrchestrationRunSummary {
        OrchestrationRunSummary {
            id: self.id.clone(),
            project_id: self.project_id.clone(),
            strategy: self.strategy,
            entry_alias: self.entry_alias.clone(),
            objective: self.objective.clone(),
            status: self.status,
            paused_from_status: self.paused_from_status,
            pause_reason: self.pause_reason.clone(),
            stop_reason: self.stop_reason,
            branch: self.branch.clone(),
            landing_status: self.landing_status.clone(),
            current_round: self.current_round,
            current_generation: self.current_generation,
            milestones_completed,
            milestones_total,
            total_input_tokens: self.total_input_tokens,
            total_output_tokens: self.total_output_tokens,
            created_at: self.created_at,
            updated_at: self.updated_at,
            finished_at: self.finished_at,
        }
    }
}

fn encode_distiller_status(status: &DistillerStatus) -> String {
    match status {
        DistillerStatus::Succeeded => "succeeded".to_owned(),
        DistillerStatus::Skipped => "skipped".to_owned(),
        DistillerStatus::Degraded { reason } => format!("degraded:{reason}"),
    }
}

fn decode_distiller_status(raw: &str) -> Result<DistillerStatus> {
    if raw == "succeeded" {
        Ok(DistillerStatus::Succeeded)
    } else if raw == "skipped" {
        Ok(DistillerStatus::Skipped)
    } else if let Some(reason) = raw.strip_prefix("degraded:") {
        Ok(DistillerStatus::Degraded {
            reason: reason.to_owned(),
        })
    } else {
        Err(StoreError::Serde(serde_json::Error::io(
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown distiller_status: {raw}"),
            ),
        )))
    }
}

fn opt_json_to_str<T: Serialize>(value: &Option<T>) -> Result<Option<String>> {
    value.as_ref().map(serde_json::to_string).transpose().map_err(StoreError::from)
}

fn opt_str_to_json<T: serde::de::DeserializeOwned>(raw: Option<String>) -> Result<Option<T>> {
    raw.as_deref().map(serde_json::from_str).transpose().map_err(StoreError::from)
}

pub(crate) fn upsert_run(tx: &Transaction<'_>, r: &OrchestrationRunRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO orchestration_runs (
            id, project_id, strategy, entry_alias, objective, constraints_json,
            status, paused_from_status, paused_cursor_json, pause_reason_json, stop_reason,
            audit_config_version, config_json, branch, base_commit_sha, best_verified_commit_sha,
            landing_status_json, current_round, current_generation, consecutive_plateau_rounds,
            last_diff_digest, total_input_tokens, total_output_tokens, created_at, updated_at, finished_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20,
            ?21, ?22, ?23, ?24, ?25, ?26
        )
        ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            strategy = excluded.strategy,
            entry_alias = excluded.entry_alias,
            objective = excluded.objective,
            constraints_json = excluded.constraints_json,
            status = excluded.status,
            paused_from_status = excluded.paused_from_status,
            paused_cursor_json = excluded.paused_cursor_json,
            pause_reason_json = excluded.pause_reason_json,
            stop_reason = excluded.stop_reason,
            audit_config_version = excluded.audit_config_version,
            config_json = excluded.config_json,
            branch = excluded.branch,
            base_commit_sha = excluded.base_commit_sha,
            best_verified_commit_sha = excluded.best_verified_commit_sha,
            landing_status_json = excluded.landing_status_json,
            current_round = excluded.current_round,
            current_generation = excluded.current_generation,
            consecutive_plateau_rounds = excluded.consecutive_plateau_rounds,
            last_diff_digest = excluded.last_diff_digest,
            total_input_tokens = excluded.total_input_tokens,
            total_output_tokens = excluded.total_output_tokens,
            updated_at = excluded.updated_at,
            finished_at = excluded.finished_at",
        params![
            r.id,
            r.project_id,
            enum_to_str(&r.strategy)?,
            r.entry_alias,
            r.objective,
            serde_json::to_string(&r.constraints)?,
            enum_to_str(&r.status)?,
            opt_enum_to_str(&r.paused_from_status)?,
            opt_json_to_str(&r.paused_cursor_json)?,
            opt_json_to_str(&r.pause_reason)?,
            opt_enum_to_str(&r.stop_reason)?,
            i64::from(r.audit_config_version),
            serde_json::to_string(&r.config)?,
            r.branch,
            r.base_commit_sha,
            r.best_verified_commit_sha,
            opt_json_to_str(&r.landing_status)?,
            i64::from(r.current_round),
            i64::from(r.current_generation),
            i64::from(r.consecutive_plateau_rounds),
            r.last_diff_digest,
            r.total_input_tokens as i64,
            r.total_output_tokens as i64,
            r.created_at,
            r.updated_at,
            r.finished_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn add_run_tokens(
    tx: &Transaction<'_>,
    run_id: &str,
    input_tokens: u64,
    output_tokens: u64,
    updated_at: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE orchestration_runs
         SET total_input_tokens = total_input_tokens + ?1,
             total_output_tokens = total_output_tokens + ?2,
             updated_at = MAX(updated_at, ?3)
         WHERE id = ?4",
        params![input_tokens as i64, output_tokens as i64, updated_at, run_id],
    )?;
    Ok(())
}

pub(crate) fn get_run(conn: &Connection, run_id: &str) -> Result<Option<OrchestrationRunRecord>> {
    conn.query_row(
        &format!("SELECT {RUN_ROW_COLS} FROM orchestration_runs WHERE id = ?1"),
        params![run_id],
        row_to_run,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_runs(
    conn: &Connection,
    project_id: Option<&str>,
    status: Option<OrchestrationRunStatus>,
    limit: Option<usize>,
) -> Result<Vec<OrchestrationRunRecord>> {
    let status_str = opt_enum_to_str(&status)?;
    let limit_i64 = limit.map(|l| l as i64);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {RUN_ROW_COLS}
         FROM orchestration_runs
         WHERE (?1 IS NULL OR project_id = ?1)
           AND (?2 IS NULL OR status = ?2)
         ORDER BY updated_at DESC, created_at DESC, id ASC
         LIMIT COALESCE(?3, -1)"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![project_id, status_str, limit_i64], row_to_run)? {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn list_run_summaries(
    conn: &Connection,
    project_id: Option<&str>,
    status: Option<OrchestrationRunStatus>,
    limit: Option<usize>,
) -> Result<Vec<OrchestrationRunSummary>> {
    let runs = list_runs(conn, project_id, status, limit)?;
    let mut stmt = conn.prepare_cached(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status = 'completed' THEN 1 ELSE 0 END), 0)
         FROM orchestration_milestones WHERE run_id = ?1",
    )?;
    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        let (total, completed): (i64, i64) =
            stmt.query_row(params![run.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        out.push(run.to_summary(completed.max(0) as u32, total.max(0) as u32));
    }
    Ok(out)
}

pub(crate) fn get_run_detail(
    conn: &Connection,
    run_id: &str,
    external_artifacts_dir: Option<PathBuf>,
) -> Result<Option<OrchestrationRunDetail>> {
    let Some(run) = get_run(conn, run_id)? else {
        return Ok(None);
    };
    let milestones = list_milestones(conn, run_id)?;
    let completed = milestones
        .iter()
        .filter(|m| m.status == swarmoo_core::MilestoneStatus::Completed)
        .count() as u32;
    let total = milestones.len() as u32;
    let generations = list_generations(conn, run_id)?;
    let latest_handoff = get_latest_rotation_handoff(conn, run_id)?;
    let audit_verdicts = list_audit_verdicts(conn, run_id, None, true)?;
    let proposed_ratchets = list_proposed_ratchets(conn, run_id, None)?;
    let worker_runs =
        scheduler_store::list_worker_runs_filtered(conn, None, None, Some(run_id), None, None)?;

    Ok(Some(OrchestrationRunDetail {
        summary: run.to_summary(completed, total),
        constraints: run.constraints,
        paused_cursor_json: run.paused_cursor_json,
        audit_config_version: run.audit_config_version,
        config: run.config,
        base_commit_sha: run.base_commit_sha,
        best_verified_commit_sha: run.best_verified_commit_sha,
        consecutive_plateau_rounds: run.consecutive_plateau_rounds,
        last_diff_digest: run.last_diff_digest,
        external_artifacts_dir,
        milestones,
        generations,
        latest_handoff,
        audit_verdicts,
        proposed_ratchets,
        worker_runs,
    }))
}

fn row_to_run(r: &Row<'_>) -> rusqlite::Result<Result<OrchestrationRunRecord>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let strategy: String = r.get(2)?;
    let entry_alias: Option<String> = r.get(3)?;
    let objective: String = r.get(4)?;
    let constraints_json: String = r.get(5)?;
    let status: String = r.get(6)?;
    let paused_from_status: Option<String> = r.get(7)?;
    let paused_cursor_json: Option<String> = r.get(8)?;
    let pause_reason_json: Option<String> = r.get(9)?;
    let stop_reason: Option<String> = r.get(10)?;
    let audit_config_version: i64 = r.get(11)?;
    let config_json: String = r.get(12)?;
    let branch: Option<String> = r.get(13)?;
    let base_commit_sha: Option<String> = r.get(14)?;
    let best_verified_commit_sha: Option<String> = r.get(15)?;
    let landing_status_json: Option<String> = r.get(16)?;
    let current_round: i64 = r.get(17)?;
    let current_generation: i64 = r.get(18)?;
    let consecutive_plateau_rounds: i64 = r.get(19)?;
    let last_diff_digest: Option<String> = r.get(20)?;
    let total_input_tokens: i64 = r.get(21)?;
    let total_output_tokens: i64 = r.get(22)?;
    let created_at: i64 = r.get(23)?;
    let updated_at: i64 = r.get(24)?;
    let finished_at: Option<i64> = r.get(25)?;
    Ok((|| {
        Ok(OrchestrationRunRecord {
            id,
            project_id,
            strategy: str_to_enum(&strategy)?,
            entry_alias,
            objective,
            constraints: serde_json::from_str(&constraints_json)?,
            status: str_to_enum(&status)?,
            paused_from_status: opt_str_to_enum(paused_from_status)?,
            paused_cursor_json: opt_str_to_json(paused_cursor_json)?,
            pause_reason: opt_str_to_json(pause_reason_json)?,
            stop_reason: opt_str_to_enum(stop_reason)?,
            audit_config_version: audit_config_version.max(0) as u32,
            config: serde_json::from_str(&config_json)?,
            branch,
            base_commit_sha,
            best_verified_commit_sha,
            landing_status: opt_str_to_json(landing_status_json)?,
            current_round: current_round.max(0) as u32,
            current_generation: current_generation.max(0) as u32,
            consecutive_plateau_rounds: consecutive_plateau_rounds.max(0) as u32,
            last_diff_digest,
            total_input_tokens: total_input_tokens.max(0) as u64,
            total_output_tokens: total_output_tokens.max(0) as u64,
            created_at,
            updated_at,
            finished_at,
        })
    })())
}

pub(crate) fn upsert_milestone(tx: &Transaction<'_>, m: &MilestoneRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO orchestration_milestones (
            run_id, id, seq_order, title, description, deps_json, execution_mode,
            scope, write_allowlist_json, protected_paths_json, allow_test_modification,
            required_audit_layers_json, criteria_json, ratchet_ids_json, status, audit_attempts,
            audit_base_commit_sha, checkpoint_commit_sha, worktree_path, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20
        )
        ON CONFLICT(run_id, id) DO UPDATE SET
            seq_order = excluded.seq_order,
            title = excluded.title,
            description = excluded.description,
            deps_json = excluded.deps_json,
            execution_mode = excluded.execution_mode,
            scope = excluded.scope,
            write_allowlist_json = excluded.write_allowlist_json,
            protected_paths_json = excluded.protected_paths_json,
            allow_test_modification = excluded.allow_test_modification,
            required_audit_layers_json = excluded.required_audit_layers_json,
            criteria_json = excluded.criteria_json,
            ratchet_ids_json = excluded.ratchet_ids_json,
            status = excluded.status,
            audit_attempts = excluded.audit_attempts,
            audit_base_commit_sha = excluded.audit_base_commit_sha,
            checkpoint_commit_sha = excluded.checkpoint_commit_sha,
            worktree_path = excluded.worktree_path,
            updated_at = excluded.updated_at",
        params![
            m.run_id,
            m.id,
            i64::from(m.seq_order),
            m.title,
            m.description,
            serde_json::to_string(&m.deps)?,
            enum_to_str(&m.execution_mode)?,
            m.scope,
            serde_json::to_string(&m.write_allowlist)?,
            serde_json::to_string(&m.protected_paths)?,
            i64::from(m.allow_test_modification),
            serde_json::to_string(&m.required_audit_layers)?,
            serde_json::to_string(&m.criteria)?,
            serde_json::to_string(&m.ratchet_ids)?,
            enum_to_str(&m.status)?,
            i64::from(m.audit_attempts),
            m.audit_base_commit_sha,
            m.checkpoint_commit_sha,
            m.worktree_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            m.updated_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_milestone(
    conn: &Connection,
    run_id: &str,
    milestone_id: &str,
) -> Result<Option<MilestoneRecord>> {
    conn.query_row(
        &format!("SELECT {MS_COLS} FROM orchestration_milestones WHERE run_id = ?1 AND id = ?2"),
        params![run_id, milestone_id],
        row_to_milestone,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_milestones(conn: &Connection, run_id: &str) -> Result<Vec<MilestoneRecord>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {MS_COLS}
         FROM orchestration_milestones
         WHERE run_id = ?1
         ORDER BY seq_order ASC, id ASC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![run_id], row_to_milestone)? {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_milestone(r: &Row<'_>) -> rusqlite::Result<Result<MilestoneRecord>> {
    let run_id: String = r.get(0)?;
    let id: String = r.get(1)?;
    let seq_order: i64 = r.get(2)?;
    let title: String = r.get(3)?;
    let description: String = r.get(4)?;
    let deps_json: String = r.get(5)?;
    let execution_mode: String = r.get(6)?;
    let scope: String = r.get(7)?;
    let write_allowlist_json: String = r.get(8)?;
    let protected_paths_json: String = r.get(9)?;
    let allow_test_modification: i64 = r.get(10)?;
    let required_audit_layers_json: String = r.get(11)?;
    let criteria_json: String = r.get(12)?;
    let ratchet_ids_json: String = r.get(13)?;
    let status: String = r.get(14)?;
    let audit_attempts: i64 = r.get(15)?;
    let audit_base_commit_sha: Option<String> = r.get(16)?;
    let checkpoint_commit_sha: Option<String> = r.get(17)?;
    let worktree_path: Option<String> = r.get(18)?;
    let updated_at: i64 = r.get(19)?;
    Ok((|| {
        let required_audit_layers: Vec<AuditLayer> =
            serde_json::from_str(&required_audit_layers_json)?;
        Ok(MilestoneRecord {
            run_id,
            id,
            seq_order: seq_order.max(0) as u32,
            title,
            description,
            deps: serde_json::from_str(&deps_json)?,
            execution_mode: str_to_enum(&execution_mode)?,
            scope,
            write_allowlist: serde_json::from_str(&write_allowlist_json)?,
            protected_paths: serde_json::from_str(&protected_paths_json)?,
            allow_test_modification: allow_test_modification != 0,
            required_audit_layers,
            criteria: serde_json::from_str(&criteria_json)?,
            ratchet_ids: serde_json::from_str(&ratchet_ids_json)?,
            status: str_to_enum(&status)?,
            audit_attempts: audit_attempts.max(0) as u32,
            audit_base_commit_sha,
            checkpoint_commit_sha,
            worktree_path: worktree_path.map(PathBuf::from),
            updated_at,
        })
    })())
}

pub(crate) fn upsert_generation(
    tx: &Transaction<'_>,
    g: &OrchestrationGenerationRecord,
) -> Result<()> {
    tx.execute(
        "INSERT INTO orchestration_generations (
            run_id, generation, milestone_id, trigger_reason, turns_executed,
            no_progress_streak, input_tokens, output_tokens, started_at, ended_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(run_id, generation) DO UPDATE SET
            milestone_id = excluded.milestone_id,
            trigger_reason = excluded.trigger_reason,
            turns_executed = excluded.turns_executed,
            no_progress_streak = excluded.no_progress_streak,
            input_tokens = excluded.input_tokens,
            output_tokens = excluded.output_tokens,
            ended_at = excluded.ended_at",
        params![
            g.run_id,
            i64::from(g.generation),
            g.milestone_id,
            g.trigger_reason,
            i64::from(g.turns_executed),
            i64::from(g.no_progress_streak),
            g.input_tokens as i64,
            g.output_tokens as i64,
            g.started_at,
            g.ended_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_generation(
    conn: &Connection,
    run_id: &str,
    generation: u32,
) -> Result<Option<OrchestrationGenerationRecord>> {
    conn.query_row(
        &format!(
            "SELECT {GEN_COLS} FROM orchestration_generations
             WHERE run_id = ?1 AND generation = ?2"
        ),
        params![run_id, i64::from(generation)],
        row_to_generation,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_generations(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<OrchestrationGenerationRecord>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {GEN_COLS} FROM orchestration_generations
         WHERE run_id = ?1 ORDER BY generation ASC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![run_id], row_to_generation)? {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_generation(r: &Row<'_>) -> rusqlite::Result<Result<OrchestrationGenerationRecord>> {
    let run_id: String = r.get(0)?;
    let generation: i64 = r.get(1)?;
    let milestone_id: Option<String> = r.get(2)?;
    let trigger_reason: String = r.get(3)?;
    let turns_executed: i64 = r.get(4)?;
    let no_progress_streak: i64 = r.get(5)?;
    let input_tokens: i64 = r.get(6)?;
    let output_tokens: i64 = r.get(7)?;
    let started_at: i64 = r.get(8)?;
    let ended_at: Option<i64> = r.get(9)?;
    Ok(Ok(OrchestrationGenerationRecord {
        run_id,
        generation: generation.max(0) as u32,
        milestone_id,
        trigger_reason,
        turns_executed: turns_executed.max(0) as u32,
        no_progress_streak: no_progress_streak.max(0) as u32,
        input_tokens: input_tokens.max(0) as u64,
        output_tokens: output_tokens.max(0) as u64,
        started_at,
        ended_at,
    }))
}

pub(crate) fn insert_handoff(tx: &Transaction<'_>, h: &GenerationHandoff) -> Result<()> {
    tx.execute(
        "INSERT INTO generation_handoffs (
            id, run_id, generation_from, generation_to, handoff_kind,
            format_version, deterministic_truth_json, truth_sha256,
            distilled_json, distiller_status, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            h.id,
            h.run_id,
            i64::from(h.generation_from),
            i64::from(h.generation_to),
            enum_to_str(&h.handoff_kind)?,
            i64::from(h.format_version),
            serde_json::to_string(&h.truth)?,
            h.truth_sha256,
            opt_json_to_str(&h.distilled)?,
            encode_distiller_status(&h.distiller_status),
            h.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_handoff(conn: &Connection, handoff_id: &str) -> Result<Option<GenerationHandoff>> {
    conn.query_row(
        &format!("SELECT {HANDOFF_COLS} FROM generation_handoffs WHERE id = ?1"),
        params![handoff_id],
        row_to_handoff,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn get_latest_rotation_handoff(
    conn: &Connection,
    run_id: &str,
) -> Result<Option<GenerationHandoff>> {
    conn.query_row(
        &format!(
            "SELECT {HANDOFF_COLS}
             FROM generation_handoffs
             WHERE run_id = ?1 AND handoff_kind != 'failover'
             ORDER BY generation_to DESC, created_at DESC, rowid DESC
             LIMIT 1"
        ),
        params![run_id],
        row_to_handoff,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn get_rotation_handoff_for_generation(
    conn: &Connection,
    run_id: &str,
    generation_to: u32,
) -> Result<Option<GenerationHandoff>> {
    conn.query_row(
        &format!(
            "SELECT {HANDOFF_COLS}
             FROM generation_handoffs
             WHERE run_id = ?1 AND generation_to = ?2 AND handoff_kind != 'failover'
             LIMIT 1"
        ),
        params![run_id, i64::from(generation_to)],
        row_to_handoff,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_handoffs(
    conn: &Connection,
    run_id: &str,
    include_failover: bool,
) -> Result<Vec<GenerationHandoff>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {HANDOFF_COLS}
         FROM generation_handoffs
         WHERE run_id = ?1
           AND (?2 = 1 OR handoff_kind != 'failover')
         ORDER BY generation_to DESC, created_at DESC, rowid DESC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![run_id, i64::from(include_failover)], row_to_handoff)? {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_handoff(r: &Row<'_>) -> rusqlite::Result<Result<GenerationHandoff>> {
    let id: String = r.get(0)?;
    let run_id: String = r.get(1)?;
    let generation_from: i64 = r.get(2)?;
    let generation_to: i64 = r.get(3)?;
    let handoff_kind: String = r.get(4)?;
    let format_version: i64 = r.get(5)?;
    let deterministic_truth_json: String = r.get(6)?;
    let truth_sha256: String = r.get(7)?;
    let distilled_json: Option<String> = r.get(8)?;
    let distiller_status: String = r.get(9)?;
    let created_at: i64 = r.get(10)?;
    Ok((|| {
        Ok(GenerationHandoff {
            id,
            run_id,
            generation_from: generation_from.max(0) as u32,
            generation_to: generation_to.max(0) as u32,
            handoff_kind: str_to_enum(&handoff_kind)?,
            format_version: format_version.max(0) as u32,
            truth: serde_json::from_str(&deterministic_truth_json)?,
            truth_sha256,
            distilled: opt_str_to_json(distilled_json)?,
            distiller_status: decode_distiller_status(&distiller_status)?,
            created_at,
        })
    })())
}

pub(crate) fn upsert_audit_verdict(tx: &Transaction<'_>, v: &AuditVerdict) -> Result<()> {
    tx.execute(
        "INSERT INTO audit_verdicts (
            id, run_id, milestone_scope, audit_attempt, layer,
            audited_diff_digest, audited_base_commit_sha, audit_config_version, superseded,
            auditor_run_id, auditor_engine, approved, winner_candidate, summary,
            findings_json, evidence_json, created_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9,
            ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17
        )
        ON CONFLICT(run_id, milestone_scope, audit_attempt, layer) DO UPDATE SET
            audited_diff_digest = excluded.audited_diff_digest,
            audited_base_commit_sha = excluded.audited_base_commit_sha,
            audit_config_version = excluded.audit_config_version,
            superseded = excluded.superseded,
            auditor_run_id = excluded.auditor_run_id,
            auditor_engine = excluded.auditor_engine,
            approved = excluded.approved,
            winner_candidate = excluded.winner_candidate,
            summary = excluded.summary,
            findings_json = excluded.findings_json,
            evidence_json = excluded.evidence_json,
            created_at = excluded.created_at",
        params![
            v.id,
            v.run_id,
            v.milestone_scope,
            i64::from(v.audit_attempt),
            enum_to_str(&v.layer)?,
            v.snapshot.audited_diff_digest,
            v.snapshot.audited_base_commit_sha,
            i64::from(v.snapshot.audit_config_version),
            i64::from(v.superseded),
            v.auditor_run_id,
            opt_enum_to_str(&v.auditor_engine)?,
            i64::from(v.approved),
            v.winner_candidate,
            v.summary,
            serde_json::to_string(&v.findings)?,
            serde_json::to_string(&v.evidence_json)?,
            v.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_audit_verdict(
    conn: &Connection,
    verdict_id: &str,
) -> Result<Option<AuditVerdict>> {
    conn.query_row(
        &format!("SELECT {VERDICT_COLS} FROM audit_verdicts WHERE id = ?1"),
        params![verdict_id],
        row_to_verdict,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_audit_verdicts(
    conn: &Connection,
    run_id: &str,
    milestone_scope: Option<&str>,
    include_superseded: bool,
) -> Result<Vec<AuditVerdict>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {VERDICT_COLS}
         FROM audit_verdicts
         WHERE run_id = ?1
           AND (?2 IS NULL OR milestone_scope = ?2)
           AND (?3 = 1 OR superseded = 0)
         ORDER BY audit_attempt ASC, created_at ASC, id ASC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(
        params![run_id, milestone_scope, i64::from(include_superseded)],
        row_to_verdict,
    )? {
        out.push(row??);
    }
    Ok(out)
}

pub(crate) fn supersede_audit_verdicts(
    tx: &Transaction<'_>,
    run_id: &str,
    milestone_scope: &str,
    audit_attempt: Option<u32>,
) -> Result<usize> {
    let changed = tx.execute(
        "UPDATE audit_verdicts
         SET superseded = 1
         WHERE run_id = ?1
           AND milestone_scope = ?2
           AND (?3 IS NULL OR audit_attempt = ?3)
           AND superseded = 0",
        params![run_id, milestone_scope, audit_attempt.map(i64::from)],
    )?;
    Ok(changed)
}

fn row_to_verdict(r: &Row<'_>) -> rusqlite::Result<Result<AuditVerdict>> {
    let id: String = r.get(0)?;
    let run_id: String = r.get(1)?;
    let milestone_scope: String = r.get(2)?;
    let audit_attempt: i64 = r.get(3)?;
    let layer: String = r.get(4)?;
    let audited_diff_digest: String = r.get(5)?;
    let audited_base_commit_sha: Option<String> = r.get(6)?;
    let audit_config_version: i64 = r.get(7)?;
    let superseded: i64 = r.get(8)?;
    let auditor_run_id: Option<String> = r.get(9)?;
    let auditor_engine: Option<String> = r.get(10)?;
    let approved: i64 = r.get(11)?;
    let winner_candidate: Option<String> = r.get(12)?;
    let summary: String = r.get(13)?;
    let findings_json: String = r.get(14)?;
    let evidence_json: String = r.get(15)?;
    let created_at: i64 = r.get(16)?;
    Ok((|| {
        Ok(AuditVerdict {
            id,
            run_id,
            milestone_scope,
            audit_attempt: audit_attempt.max(0) as u32,
            layer: str_to_enum(&layer)?,
            snapshot: AuditSnapshotRef {
                audited_diff_digest,
                audited_base_commit_sha,
                audit_config_version: audit_config_version.max(0) as u32,
            },
            superseded: superseded != 0,
            auditor_run_id,
            auditor_engine: opt_str_to_enum(auditor_engine)?,
            approved: approved != 0,
            winner_candidate,
            summary,
            findings: serde_json::from_str(&findings_json)?,
            evidence_json: serde_json::from_str(&evidence_json)?,
            created_at,
        })
    })())
}

pub(crate) fn upsert_proposed_ratchet(tx: &Transaction<'_>, p: &ProposedRatchet) -> Result<()> {
    tx.execute(
        "INSERT INTO proposed_ratchets (
            id, run_id, milestone_id, proposed_by_run_id, ratchet_json,
            rationale, status, inbox_item_id, resolved_by, resolved_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        ON CONFLICT(id) DO UPDATE SET
            milestone_id = excluded.milestone_id,
            ratchet_json = excluded.ratchet_json,
            rationale = excluded.rationale,
            status = excluded.status,
            inbox_item_id = excluded.inbox_item_id,
            resolved_by = excluded.resolved_by,
            resolved_at = excluded.resolved_at",
        params![
            p.id,
            p.run_id,
            p.milestone_id,
            p.proposed_by_run_id,
            serde_json::to_string(&p.ratchet)?,
            p.rationale,
            enum_to_str(&p.status)?,
            p.inbox_item_id,
            p.resolved_by,
            p.resolved_at,
            p.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn get_proposed_ratchet(
    conn: &Connection,
    id: &str,
) -> Result<Option<ProposedRatchet>> {
    conn.query_row(
        &format!("SELECT {RATCHET_COLS} FROM proposed_ratchets WHERE id = ?1"),
        params![id],
        row_to_proposed_ratchet,
    )
    .optional()
    .map_err(StoreError::from)
    .and_then(|opt| opt.transpose())
}

pub(crate) fn list_proposed_ratchets(
    conn: &Connection,
    run_id: &str,
    status: Option<ProposedRatchetStatus>,
) -> Result<Vec<ProposedRatchet>> {
    let status_str = opt_enum_to_str(&status)?;
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {RATCHET_COLS}
         FROM proposed_ratchets
         WHERE run_id = ?1
           AND (?2 IS NULL OR status = ?2)
         ORDER BY created_at ASC, id ASC"
    ))?;
    let mut out = Vec::new();
    for row in stmt.query_map(params![run_id, status_str], row_to_proposed_ratchet)? {
        out.push(row??);
    }
    Ok(out)
}

fn row_to_proposed_ratchet(r: &Row<'_>) -> rusqlite::Result<Result<ProposedRatchet>> {
    let id: String = r.get(0)?;
    let run_id: String = r.get(1)?;
    let milestone_id: Option<String> = r.get(2)?;
    let proposed_by_run_id: String = r.get(3)?;
    let ratchet_json: String = r.get(4)?;
    let rationale: String = r.get(5)?;
    let status: String = r.get(6)?;
    let inbox_item_id: Option<String> = r.get(7)?;
    let resolved_by: Option<String> = r.get(8)?;
    let resolved_at: Option<i64> = r.get(9)?;
    let created_at: i64 = r.get(10)?;
    Ok((|| {
        Ok(ProposedRatchet {
            id,
            run_id,
            milestone_id,
            proposed_by_run_id,
            ratchet: serde_json::from_str(&ratchet_json)?,
            rationale,
            status: str_to_enum(&status)?,
            inbox_item_id,
            resolved_by,
            resolved_at,
            created_at,
        })
    })())
}

pub(crate) fn upsert_stall_record(tx: &Transaction<'_>, s: &SwarmStallRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO swarm_stall_records (
            fingerprint, run_id, stall_kind, target_id, trigger_ref,
            nudge_count, last_nudged_at, escalated
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(fingerprint) DO UPDATE SET
            nudge_count = excluded.nudge_count,
            last_nudged_at = excluded.last_nudged_at,
            escalated = excluded.escalated",
        params![
            s.fingerprint,
            s.run_id,
            s.stall_kind,
            s.target_id,
            s.trigger_ref,
            i64::from(s.nudge_count),
            s.last_nudged_at,
            i64::from(s.escalated),
        ],
    )?;
    Ok(())
}

pub(crate) fn get_stall_record(
    conn: &Connection,
    fingerprint: &str,
) -> Result<Option<SwarmStallRecord>> {
    conn.query_row(
        &format!("SELECT {STALL_COLS} FROM swarm_stall_records WHERE fingerprint = ?1"),
        params![fingerprint],
        row_to_stall_record,
    )
    .optional()
    .map_err(StoreError::from)
}

pub(crate) fn list_stall_records(
    conn: &Connection,
    run_id: &str,
    escalated: Option<bool>,
) -> Result<Vec<SwarmStallRecord>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {STALL_COLS}
         FROM swarm_stall_records
         WHERE run_id = ?1
           AND (?2 IS NULL OR escalated = ?2)
         ORDER BY fingerprint ASC"
    ))?;
    let rows = stmt.query_map(params![run_id, escalated.map(i64::from)], row_to_stall_record)?;
    rows.map(|r| r.map_err(StoreError::from)).collect()
}

pub(crate) fn delete_stall_record(tx: &Transaction<'_>, fingerprint: &str) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM swarm_stall_records WHERE fingerprint = ?1",
        params![fingerprint],
    )?)
}

fn row_to_stall_record(r: &Row<'_>) -> rusqlite::Result<SwarmStallRecord> {
    let nudge_count: i64 = r.get(5)?;
    let escalated: i64 = r.get(7)?;
    Ok(SwarmStallRecord {
        fingerprint: r.get(0)?,
        run_id: r.get(1)?,
        stall_kind: r.get(2)?,
        target_id: r.get(3)?,
        trigger_ref: r.get(4)?,
        nudge_count: nudge_count.max(0) as u32,
        last_nudged_at: r.get(6)?,
        escalated: escalated != 0,
    })
}

pub(crate) fn record_audit_verdict_and_update_milestone(
    tx: &Transaction<'_>,
    verdict: &AuditVerdict,
    milestone_id: &str,
    new_status: MilestoneStatus,
    audit_attempts: Option<u32>,
    checkpoint_commit_sha: Option<&str>,
    updated_at: i64,
) -> Result<()> {
    upsert_audit_verdict(tx, verdict)?;
    let changed = tx.execute(
        "UPDATE orchestration_milestones
         SET status = ?1,
             audit_attempts = COALESCE(?2, audit_attempts),
             checkpoint_commit_sha = COALESCE(?3, checkpoint_commit_sha),
             updated_at = ?4
         WHERE run_id = ?5 AND id = ?6",
        params![
            enum_to_str(&new_status)?,
            audit_attempts.map(i64::from),
            checkpoint_commit_sha,
            updated_at,
            verdict.run_id,
            milestone_id,
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!(
            "milestone:{}:{milestone_id}",
            verdict.run_id
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn approve_plan_and_resolve_inbox(
    tx: &Transaction<'_>,
    run_id: &str,
    milestones: &[MilestoneRecord],
    next_run_status: OrchestrationRunStatus,
    bump_audit_config_version: bool,
    inbox_item_id: Option<&str>,
    inbox_status: InboxStatus,
    resolution_note: Option<&str>,
    updated_at: i64,
) -> Result<Option<InboxItem>> {
    for ms in milestones {
        if ms.run_id != run_id {
            return Err(StoreError::NotFound(format!(
                "milestone_run_mismatch:{}:{run_id}",
                ms.run_id
            )));
        }
        upsert_milestone(tx, ms)?;
    }
    let bump = i64::from(bump_audit_config_version);
    let changed = tx.execute(
        "UPDATE orchestration_runs
         SET status = ?1,
             audit_config_version = audit_config_version + ?2,
             updated_at = ?3
         WHERE id = ?4",
        params![enum_to_str(&next_run_status)?, bump, updated_at, run_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("orchestration_run:{run_id}")));
    }
    inbox_item_id
        .map(|id| writer::resolve_inbox_item_with_note(tx, id, inbox_status, resolution_note))
        .transpose()
}

pub(crate) fn resolve_proposed_ratchet_and_inbox(
    tx: &Transaction<'_>,
    ratchet_id: &str,
    status: ProposedRatchetStatus,
    resolved_by: &str,
    resolved_at: i64,
    bump_run_audit_config_version: bool,
    resolution_note: Option<&str>,
) -> Result<(ProposedRatchet, Option<InboxItem>)> {
    let mut ratchet = tx
        .query_row(
            &format!("SELECT {RATCHET_COLS} FROM proposed_ratchets WHERE id = ?1"),
            params![ratchet_id],
            row_to_proposed_ratchet,
        )
        .optional()
        .map_err(StoreError::from)?
        .transpose()?
        .ok_or_else(|| StoreError::NotFound(format!("proposed_ratchet:{ratchet_id}")))?;

    tx.execute(
        "UPDATE proposed_ratchets
         SET status = ?1, resolved_by = ?2, resolved_at = ?3
         WHERE id = ?4",
        params![enum_to_str(&status)?, resolved_by, resolved_at, ratchet_id],
    )?;
    ratchet.status = status;
    ratchet.resolved_by = Some(resolved_by.to_owned());
    ratchet.resolved_at = Some(resolved_at);

    let bump = i64::from(bump_run_audit_config_version);
    let changed = tx.execute(
        "UPDATE orchestration_runs
         SET audit_config_version = audit_config_version + ?1,
             updated_at = ?2
         WHERE id = ?3",
        params![bump, resolved_at, ratchet.run_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!(
            "orchestration_run:{}",
            ratchet.run_id
        )));
    }

    let inbox_status = match status {
        ProposedRatchetStatus::Approved => InboxStatus::Approved,
        ProposedRatchetStatus::Rejected => InboxStatus::Rejected,
        ProposedRatchetStatus::PendingApproval => InboxStatus::Pending,
    };
    let resolved_inbox = ratchet
        .inbox_item_id
        .as_deref()
        .map(|id| writer::resolve_inbox_item_with_note(tx, id, inbox_status, resolution_note))
        .transpose()?;

    Ok((ratchet, resolved_inbox))
}

pub(crate) fn commit_generation_handoff_and_transition(
    tx: &Transaction<'_>,
    handoff: &GenerationHandoff,
    end_generation_at: Option<i64>,
    next_generation: Option<&OrchestrationGenerationRecord>,
    next_run_status: Option<OrchestrationRunStatus>,
    updated_at: i64,
) -> Result<()> {
    if handoff.handoff_kind != HandoffKind::Failover
        && let Some(ended_at) = end_generation_at
    {
        tx.execute(
            "UPDATE orchestration_generations
             SET ended_at = ?1
             WHERE run_id = ?2 AND generation = ?3",
            params![ended_at, handoff.run_id, i64::from(handoff.generation_from)],
        )?;
    }

    insert_handoff(tx, handoff)?;

    let status_str = opt_enum_to_str(&next_run_status)?;
    let changed = if let Some(next_gen) = next_generation {
        if next_gen.run_id != handoff.run_id {
            return Err(StoreError::NotFound(format!(
                "generation_run_mismatch:{}:{}",
                next_gen.run_id, handoff.run_id
            )));
        }
        upsert_generation(tx, next_gen)?;
        tx.execute(
            "UPDATE orchestration_runs
             SET current_generation = ?1,
                 status = COALESCE(?2, status),
                 updated_at = ?3
             WHERE id = ?4",
            params![
                i64::from(next_gen.generation),
                status_str,
                updated_at,
                handoff.run_id,
            ],
        )?
    } else {
        tx.execute(
            "UPDATE orchestration_runs
             SET status = COALESCE(?1, status),
                 updated_at = ?2
             WHERE id = ?3",
            params![status_str, updated_at, handoff.run_id],
        )?
    };
    if changed == 0 {
        return Err(StoreError::NotFound(format!(
            "orchestration_run:{}",
            handoff.run_id
        )));
    }
    Ok(())
}

pub(crate) fn append_swarm_bus_message(
    tx: &Transaction<'_>,
    msg: &SwarmBusMessage,
) -> Result<SwarmBusMessage> {
    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM swarm_bus_messages WHERE run_id = ?1",
        params![msg.run_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO swarm_bus_messages (
            run_id, seq, channel, sender_id, kind, content, mentions_json,
            reply_to_seq, requires_ack, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            msg.run_id,
            next_seq,
            msg.channel,
            msg.sender_id,
            enum_to_str(&msg.kind)?,
            msg.content,
            serde_json::to_string(&msg.mentions)?,
            msg.reply_to_seq.map(|s| s as i64),
            i64::from(msg.requires_ack),
            msg.created_at,
        ],
    )?;

    if let Some(reply_to) = msg.reply_to_seq {
        let target_exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM swarm_bus_messages WHERE run_id = ?1 AND seq = ?2",
            params![msg.run_id, reply_to as i64],
            |r| r.get(0),
        )?;
        if target_exists == 0 {
            return Err(StoreError::NotFound(format!(
                "swarm_bus:{}:{reply_to}",
                msg.run_id
            )));
        }
        tx.execute(
            "INSERT OR IGNORE INTO swarm_bus_acks (run_id, seq, actor_id, acked_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![msg.run_id, reply_to as i64, msg.sender_id, msg.created_at],
        )?;
    }

    Ok(SwarmBusMessage {
        seq: next_seq.max(0) as u64,
        acked_by: Vec::new(),
        ..msg.clone()
    })
}

pub(crate) fn ack_swarm_bus_message(
    tx: &Transaction<'_>,
    run_id: &str,
    seq: u64,
    actor_id: &str,
    acked_at: i64,
) -> Result<usize> {
    let exists: i64 = tx.query_row(
        "SELECT COUNT(*) FROM swarm_bus_messages WHERE run_id = ?1 AND seq = ?2",
        params![run_id, seq as i64],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Err(StoreError::NotFound(format!("swarm_bus:{run_id}:{seq}")));
    }
    Ok(tx.execute(
        "INSERT OR IGNORE INTO swarm_bus_acks (run_id, seq, actor_id, acked_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![run_id, seq as i64, actor_id, acked_at],
    )?)
}

pub(crate) fn list_swarm_bus_messages(
    conn: &Connection,
    run_id: &str,
    channel: Option<&str>,
    after_seq: Option<u64>,
    limit: Option<usize>,
) -> Result<Vec<SwarmBusMessage>> {
    let after_i64 = after_seq.map(|s| s as i64);
    let limit_i64 = limit.map(|l| l as i64);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BUS_COLS}
         FROM swarm_bus_messages
         WHERE run_id = ?1
           AND (?2 IS NULL OR channel = ?2)
           AND (?3 IS NULL OR seq > ?3)
         ORDER BY seq ASC
         LIMIT COALESCE(?4, -1)"
    ))?;
    let mut ack_stmt = conn.prepare_cached(
        "SELECT actor_id, acked_at
         FROM swarm_bus_acks
         WHERE run_id = ?1 AND seq = ?2
         ORDER BY acked_at ASC, actor_id ASC",
    )?;

    let mut out = Vec::new();
    for row in stmt.query_map(params![run_id, channel, after_i64, limit_i64], row_to_bus_msg)? {
        let mut msg = row??;
        let ack_rows = ack_stmt.query_map(params![msg.run_id, msg.seq as i64], |r| {
            Ok(SwarmBusAck {
                actor_id: r.get(0)?,
                acked_at: r.get(1)?,
            })
        })?;
        msg.acked_by = ack_rows.collect::<rusqlite::Result<Vec<_>>>()?;
        out.push(msg);
    }
    Ok(out)
}

fn row_to_bus_msg(r: &Row<'_>) -> rusqlite::Result<Result<SwarmBusMessage>> {
    let run_id: String = r.get(0)?;
    let seq: i64 = r.get(1)?;
    let channel: String = r.get(2)?;
    let sender_id: String = r.get(3)?;
    let kind: String = r.get(4)?;
    let content: String = r.get(5)?;
    let mentions_json: String = r.get(6)?;
    let reply_to_seq: Option<i64> = r.get(7)?;
    let requires_ack: i64 = r.get(8)?;
    let created_at: i64 = r.get(9)?;
    Ok((|| {
        Ok(SwarmBusMessage {
            run_id,
            seq: seq.max(0) as u64,
            channel,
            sender_id,
            kind: str_to_enum(&kind)?,
            content,
            mentions: serde_json::from_str(&mentions_json)?,
            reply_to_seq: reply_to_seq.map(|s| s.max(0) as u64),
            requires_ack: requires_ack != 0,
            acked_by: Vec::new(),
            created_at,
        })
    })())
}
