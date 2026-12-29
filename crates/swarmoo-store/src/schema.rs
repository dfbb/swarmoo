use rusqlite::{Connection, TransactionBehavior};

use crate::error::Result;

pub const SCHEMA_VERSION: i32 = 3;

pub const WRITER_PRAGMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 4000;
"#;

pub const READER_PRAGMA_SQL: &str = r#"
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
PRAGMA query_only = ON;
"#;

pub const INIT_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
PRAGMA wal_autocheckpoint = 4000;

CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    primary_repo_path TEXT NOT NULL,
    readonly_repos_json TEXT NOT NULL,
    safety_mode TEXT NOT NULL,
    jrpg_theme TEXT NOT NULL,
    template_source TEXT,
    config_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bots (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    nickname TEXT NOT NULL,
    avatar_id TEXT NOT NULL,
    engine TEXT NOT NULL,
    role TEXT NOT NULL,
    model_slot TEXT NOT NULL,
    safety_mode TEXT,
    account_profile TEXT,
    mcp_enabled INTEGER NOT NULL,
    state TEXT NOT NULL,
    worktree_path TEXT,
    bare_profile INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bots_project ON bots(project_id);

CREATE TABLE IF NOT EXISTS chat_messages (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    sender_bot_id TEXT NOT NULL,
    priority INTEGER NOT NULL,
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_chat_proj_chan_time
    ON chat_messages(project_id, channel_id, created_at);

CREATE TABLE IF NOT EXISTS inbox_items (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    target_bot_id TEXT,
    project_id TEXT,
    category TEXT NOT NULL,
    status TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    pow_evidence_json TEXT,
    priority INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_inbox_scope_status_time
    ON inbox_items(scope, status, priority DESC, created_at ASC);

CREATE TABLE IF NOT EXISTS blackboard_entries (
    namespace TEXT NOT NULL,
    key TEXT NOT NULL,
    version INTEGER NOT NULL,
    value_json TEXT NOT NULL,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (namespace, key)
);

CREATE TABLE IF NOT EXISTS blackboard_tasks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    swarm_id TEXT,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL,
    lane TEXT NOT NULL DEFAULT 'standard',
    execution_mode TEXT NOT NULL DEFAULT 'single',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    scenarios_json TEXT NOT NULL DEFAULT '[]',
    prompt_override TEXT,
    skill_ops_json TEXT NOT NULL DEFAULT '[]',
    ratchets_json TEXT NOT NULL DEFAULT '[]',
    spec_key TEXT,
    race_engines_json TEXT NOT NULL DEFAULT '[]',
    active_run_ids_json TEXT NOT NULL DEFAULT '[]',
    winner_run_id TEXT,
    resolved_bundle_hash TEXT,
    assignee_bot_id TEXT,
    branch TEXT,
    status TEXT NOT NULL,
    pow_status TEXT,
    pow_evidence_json TEXT,
    review_rounds INTEGER NOT NULL DEFAULT 0,
    ratchet_attempts INTEGER NOT NULL DEFAULT 0,
    review_reports_json TEXT NOT NULL DEFAULT '[]',
    orchestration_run_id TEXT,
    milestone_id TEXT,
    local_task_id TEXT,
    criteria_json TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS idx_tasks_project ON blackboard_tasks(project_id);
CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON blackboard_tasks(project_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_orch_run ON blackboard_tasks(orchestration_run_id);

CREATE TABLE IF NOT EXISTS event_queue (
    id TEXT PRIMARY KEY,
    dedup_key TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    target_bot_id TEXT,
    priority INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_retry_at INTEGER NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_event_queue_dequeue
    ON event_queue(status, next_retry_at, priority DESC, created_at ASC);

CREATE TABLE IF NOT EXISTS memory_entries (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    tier TEXT NOT NULL,
    ref_key TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_proj_tier ON memory_entries(project_id, tier, created_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
    entry_id UNINDEXED,
    project_id UNINDEXED,
    tier UNINDEXED,
    ref_key,
    content
);

CREATE TABLE IF NOT EXISTS cost_ledger (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    bot_id TEXT NOT NULL,
    role TEXT NOT NULL,
    engine TEXT NOT NULL,
    model_slot TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    turns INTEGER NOT NULL,
    est_usage_json TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cost_ledger_project ON cost_ledger(project_id, created_at);

CREATE TABLE IF NOT EXISTS worker_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    parent_run_id TEXT,
    attempt INTEGER NOT NULL,
    role TEXT NOT NULL,
    engine TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    cli_session_id TEXT,
    worktree_path TEXT NOT NULL,
    branch TEXT,
    bundle_hash TEXT NOT NULL,
    read_only INTEGER NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    fallback_warning TEXT,
    error_summary TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    orchestration_run_id TEXT,
    milestone_id TEXT,
    generation INTEGER
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_task ON worker_runs(task_id, started_at);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project_status ON worker_runs(project_id, status);
CREATE INDEX IF NOT EXISTS idx_worker_runs_orch_run ON worker_runs(orchestration_run_id);

CREATE TABLE IF NOT EXISTS scope_leases (
    lease_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE,
    holder_run_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    write_allowlist_json TEXT NOT NULL,
    acquired_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scope_leases_project ON scope_leases(project_id);

CREATE TABLE IF NOT EXISTS capability_bindings (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL DEFAULT '',
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    prompt_override TEXT,
    prompt_version_json TEXT NOT NULL,
    scenarios_json TEXT NOT NULL,
    skill_ops_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(project_id, scope_kind, scope_id)
);
CREATE INDEX IF NOT EXISTS idx_cap_bindings_lookup
    ON capability_bindings(project_id, scope_kind, scope_id);

CREATE TABLE IF NOT EXISTS skill_script_trust (
    skill_id TEXT NOT NULL,
    layer TEXT NOT NULL,
    scripts_tree_sha256 TEXT NOT NULL,
    trusted INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (skill_id, layer)
);

CREATE TABLE IF NOT EXISTS skill_telemetry (
    skill_id TEXT PRIMARY KEY,
    hit_count INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER,
    last_caller_id TEXT
);

CREATE TABLE IF NOT EXISTS orchestration_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    strategy TEXT NOT NULL,
    entry_alias TEXT,
    objective TEXT NOT NULL,
    constraints_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    paused_from_status TEXT,
    paused_cursor_json TEXT,
    pause_reason_json TEXT,
    stop_reason TEXT,
    audit_config_version INTEGER NOT NULL DEFAULT 1,
    config_json TEXT NOT NULL,
    branch TEXT,
    base_commit_sha TEXT,
    best_verified_commit_sha TEXT,
    landing_status_json TEXT,
    current_round INTEGER NOT NULL DEFAULT 0,
    current_generation INTEGER NOT NULL DEFAULT 1,
    consecutive_plateau_rounds INTEGER NOT NULL DEFAULT 0,
    last_diff_digest TEXT,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_output_tokens INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_orch_runs_project_status
    ON orchestration_runs(project_id, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS orchestration_milestones (
    run_id TEXT NOT NULL,
    id TEXT NOT NULL,
    seq_order INTEGER NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL DEFAULT '[]',
    execution_mode TEXT NOT NULL DEFAULT 'single_worker',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    protected_paths_json TEXT NOT NULL DEFAULT '[]',
    allow_test_modification INTEGER NOT NULL DEFAULT 0,
    required_audit_layers_json TEXT NOT NULL,
    criteria_json TEXT NOT NULL DEFAULT '[]',
    ratchet_ids_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    audit_attempts INTEGER NOT NULL DEFAULT 0,
    audit_base_commit_sha TEXT,
    checkpoint_commit_sha TEXT,
    worktree_path TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, id)
);
CREATE INDEX IF NOT EXISTS idx_orch_milestones_run ON orchestration_milestones(run_id, seq_order);

CREATE TABLE IF NOT EXISTS orchestration_generations (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    milestone_id TEXT,
    trigger_reason TEXT NOT NULL,
    turns_executed INTEGER NOT NULL DEFAULT 0,
    no_progress_streak INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    PRIMARY KEY (run_id, generation)
);

CREATE TABLE IF NOT EXISTS generation_handoffs (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    generation_from INTEGER NOT NULL,
    generation_to INTEGER NOT NULL,
    handoff_kind TEXT NOT NULL,
    format_version INTEGER NOT NULL DEFAULT 1,
    deterministic_truth_json TEXT NOT NULL,
    truth_sha256 TEXT NOT NULL,
    distilled_json TEXT,
    distiller_status TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_handoffs_unique_rotation
    ON generation_handoffs(run_id, generation_to)
    WHERE handoff_kind != 'failover';
CREATE INDEX IF NOT EXISTS idx_handoffs_run_gen
    ON generation_handoffs(run_id, generation_to DESC, created_at DESC);

CREATE TABLE IF NOT EXISTS audit_verdicts (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_scope TEXT NOT NULL,
    audit_attempt INTEGER NOT NULL,
    layer TEXT NOT NULL,
    audited_diff_digest TEXT NOT NULL,
    audited_base_commit_sha TEXT,
    audit_config_version INTEGER NOT NULL,
    superseded INTEGER NOT NULL DEFAULT 0,
    auditor_run_id TEXT,
    auditor_engine TEXT,
    approved INTEGER NOT NULL,
    winner_candidate TEXT,
    summary TEXT NOT NULL,
    findings_json TEXT NOT NULL DEFAULT '[]',
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    UNIQUE(run_id, milestone_scope, audit_attempt, layer)
);

CREATE TABLE IF NOT EXISTS proposed_ratchets (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_id TEXT,
    proposed_by_run_id TEXT NOT NULL,
    ratchet_json TEXT NOT NULL,
    rationale TEXT NOT NULL,
    status TEXT NOT NULL,
    inbox_item_id TEXT,
    resolved_by TEXT,
    resolved_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proposed_ratchets_run ON proposed_ratchets(run_id, status);

CREATE TABLE IF NOT EXISTS swarm_bus_messages (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    channel TEXT NOT NULL DEFAULT 'general',
    sender_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    reply_to_seq INTEGER,
    requires_ack INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_swarm_bus_channel ON swarm_bus_messages(run_id, channel, seq);

CREATE TABLE IF NOT EXISTS swarm_bus_acks (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    actor_id TEXT NOT NULL,
    acked_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq, actor_id)
);

CREATE TABLE IF NOT EXISTS swarm_stall_records (
    fingerprint TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    stall_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    nudge_count INTEGER NOT NULL DEFAULT 0,
    last_nudged_at INTEGER,
    escalated INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_swarm_stalls_run ON swarm_stall_records(run_id, escalated);

PRAGMA user_version = 3;
"#;

const V2_NEW_TABLES_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON blackboard_tasks(project_id, status);

CREATE TABLE IF NOT EXISTS worker_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    parent_run_id TEXT,
    attempt INTEGER NOT NULL,
    role TEXT NOT NULL,
    engine TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    cli_session_id TEXT,
    worktree_path TEXT NOT NULL,
    branch TEXT,
    bundle_hash TEXT NOT NULL,
    read_only INTEGER NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    fallback_warning TEXT,
    error_summary TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER,
    orchestration_run_id TEXT,
    milestone_id TEXT,
    generation INTEGER
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_task ON worker_runs(task_id, started_at);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project_status ON worker_runs(project_id, status);
CREATE INDEX IF NOT EXISTS idx_worker_runs_orch_run ON worker_runs(orchestration_run_id);

CREATE TABLE IF NOT EXISTS scope_leases (
    lease_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE,
    holder_run_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    write_allowlist_json TEXT NOT NULL,
    acquired_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scope_leases_project ON scope_leases(project_id);

CREATE TABLE IF NOT EXISTS capability_bindings (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL DEFAULT '',
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    prompt_override TEXT,
    prompt_version_json TEXT NOT NULL,
    scenarios_json TEXT NOT NULL,
    skill_ops_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(project_id, scope_kind, scope_id)
);
CREATE INDEX IF NOT EXISTS idx_cap_bindings_lookup
    ON capability_bindings(project_id, scope_kind, scope_id);

CREATE TABLE IF NOT EXISTS skill_script_trust (
    skill_id TEXT NOT NULL,
    layer TEXT NOT NULL,
    scripts_tree_sha256 TEXT NOT NULL,
    trusted INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (skill_id, layer)
);

CREATE TABLE IF NOT EXISTS skill_telemetry (
    skill_id TEXT PRIMARY KEY,
    hit_count INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER,
    last_caller_id TEXT
);
"#;

const V2_TASK_COLUMNS: &[(&str, &str)] = &[
    ("description", "TEXT NOT NULL DEFAULT ''"),
    ("lane", "TEXT NOT NULL DEFAULT 'standard'"),
    ("execution_mode", "TEXT NOT NULL DEFAULT 'single'"),
    ("scope", "TEXT NOT NULL DEFAULT 'repo-root'"),
    ("write_allowlist_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("scenarios_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("prompt_override", "TEXT"),
    ("skill_ops_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("ratchets_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("spec_key", "TEXT"),
    ("race_engines_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("active_run_ids_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("winner_run_id", "TEXT"),
    ("resolved_bundle_hash", "TEXT"),
    ("ratchet_attempts", "INTEGER NOT NULL DEFAULT 0"),
    ("review_reports_json", "TEXT NOT NULL DEFAULT '[]'"),
];

pub(crate) fn migrate_v1_to_v2(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(WRITER_PRAGMA_SQL)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    add_missing_columns(&tx, "blackboard_tasks", V2_TASK_COLUMNS)?;
    tx.execute("DELETE FROM bots WHERE role = 'human'", [])?;
    tx.execute_batch(V2_NEW_TABLES_SQL)?;
    tx.execute_batch("PRAGMA user_version = 2;")?;
    tx.commit()?;
    Ok(())
}

const V3_TASK_COLUMNS: &[(&str, &str)] = &[
    ("orchestration_run_id", "TEXT"),
    ("milestone_id", "TEXT"),
    ("local_task_id", "TEXT"),
    ("criteria_json", "TEXT NOT NULL DEFAULT '[]'"),
];

const V3_WORKER_RUN_COLUMNS: &[(&str, &str)] = &[
    ("orchestration_run_id", "TEXT"),
    ("milestone_id", "TEXT"),
    ("generation", "INTEGER"),
];

const V3_NEW_TABLES_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_tasks_orch_run ON blackboard_tasks(orchestration_run_id);
CREATE INDEX IF NOT EXISTS idx_worker_runs_orch_run ON worker_runs(orchestration_run_id);

CREATE TABLE IF NOT EXISTS orchestration_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    strategy TEXT NOT NULL,
    entry_alias TEXT,
    objective TEXT NOT NULL,
    constraints_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    paused_from_status TEXT,
    paused_cursor_json TEXT,
    pause_reason_json TEXT,
    stop_reason TEXT,
    audit_config_version INTEGER NOT NULL DEFAULT 1,
    config_json TEXT NOT NULL,
    branch TEXT,
    base_commit_sha TEXT,
    best_verified_commit_sha TEXT,
    landing_status_json TEXT,
    current_round INTEGER NOT NULL DEFAULT 0,
    current_generation INTEGER NOT NULL DEFAULT 1,
    consecutive_plateau_rounds INTEGER NOT NULL DEFAULT 0,
    last_diff_digest TEXT,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_output_tokens INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_orch_runs_project_status
    ON orchestration_runs(project_id, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS orchestration_milestones (
    run_id TEXT NOT NULL,
    id TEXT NOT NULL,
    seq_order INTEGER NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL DEFAULT '[]',
    execution_mode TEXT NOT NULL DEFAULT 'single_worker',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    protected_paths_json TEXT NOT NULL DEFAULT '[]',
    allow_test_modification INTEGER NOT NULL DEFAULT 0,
    required_audit_layers_json TEXT NOT NULL,
    criteria_json TEXT NOT NULL DEFAULT '[]',
    ratchet_ids_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    audit_attempts INTEGER NOT NULL DEFAULT 0,
    audit_base_commit_sha TEXT,
    checkpoint_commit_sha TEXT,
    worktree_path TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, id)
);
CREATE INDEX IF NOT EXISTS idx_orch_milestones_run ON orchestration_milestones(run_id, seq_order);

CREATE TABLE IF NOT EXISTS orchestration_generations (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    milestone_id TEXT,
    trigger_reason TEXT NOT NULL,
    turns_executed INTEGER NOT NULL DEFAULT 0,
    no_progress_streak INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    PRIMARY KEY (run_id, generation)
);

CREATE TABLE IF NOT EXISTS generation_handoffs (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    generation_from INTEGER NOT NULL,
    generation_to INTEGER NOT NULL,
    handoff_kind TEXT NOT NULL,
    format_version INTEGER NOT NULL DEFAULT 1,
    deterministic_truth_json TEXT NOT NULL,
    truth_sha256 TEXT NOT NULL,
    distilled_json TEXT,
    distiller_status TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_handoffs_unique_rotation
    ON generation_handoffs(run_id, generation_to)
    WHERE handoff_kind != 'failover';
CREATE INDEX IF NOT EXISTS idx_handoffs_run_gen
    ON generation_handoffs(run_id, generation_to DESC, created_at DESC);

CREATE TABLE IF NOT EXISTS audit_verdicts (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_scope TEXT NOT NULL,
    audit_attempt INTEGER NOT NULL,
    layer TEXT NOT NULL,
    audited_diff_digest TEXT NOT NULL,
    audited_base_commit_sha TEXT,
    audit_config_version INTEGER NOT NULL,
    superseded INTEGER NOT NULL DEFAULT 0,
    auditor_run_id TEXT,
    auditor_engine TEXT,
    approved INTEGER NOT NULL,
    winner_candidate TEXT,
    summary TEXT NOT NULL,
    findings_json TEXT NOT NULL DEFAULT '[]',
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    UNIQUE(run_id, milestone_scope, audit_attempt, layer)
);

CREATE TABLE IF NOT EXISTS proposed_ratchets (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_id TEXT,
    proposed_by_run_id TEXT NOT NULL,
    ratchet_json TEXT NOT NULL,
    rationale TEXT NOT NULL,
    status TEXT NOT NULL,
    inbox_item_id TEXT,
    resolved_by TEXT,
    resolved_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proposed_ratchets_run ON proposed_ratchets(run_id, status);

CREATE TABLE IF NOT EXISTS swarm_bus_messages (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    channel TEXT NOT NULL DEFAULT 'general',
    sender_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    reply_to_seq INTEGER,
    requires_ack INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_swarm_bus_channel ON swarm_bus_messages(run_id, channel, seq);

CREATE TABLE IF NOT EXISTS swarm_bus_acks (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    actor_id TEXT NOT NULL,
    acked_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq, actor_id)
);

CREATE TABLE IF NOT EXISTS swarm_stall_records (
    fingerprint TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    stall_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    nudge_count INTEGER NOT NULL DEFAULT 0,
    last_nudged_at INTEGER,
    escalated INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_swarm_stalls_run ON swarm_stall_records(run_id, escalated);
"#;

pub(crate) fn migrate_v2_to_v3(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(WRITER_PRAGMA_SQL)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    add_missing_columns(&tx, "blackboard_tasks", V3_TASK_COLUMNS)?;
    add_missing_columns(&tx, "worker_runs", V3_WORKER_RUN_COLUMNS)?;
    tx.execute_batch(V3_NEW_TABLES_SQL)?;
    tx.execute_batch("PRAGMA user_version = 3;")?;
    tx.commit()?;
    Ok(())
}

fn add_missing_columns(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    columns: &[(&str, &str)],
) -> Result<()> {
    let existing: Vec<String> = {
        let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (col, spec) in columns {
        if !existing.iter().any(|c| c == col) {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {spec};"))?;
        }
    }
    Ok(())
}
