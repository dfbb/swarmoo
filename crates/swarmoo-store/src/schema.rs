use rusqlite::{Connection, TransactionBehavior};

use crate::error::Result;

pub const SCHEMA_VERSION: i32 = 2;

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
    review_reports_json TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS idx_tasks_project ON blackboard_tasks(project_id);
CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON blackboard_tasks(project_id, status);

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
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_task ON worker_runs(task_id, started_at);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project_status ON worker_runs(project_id, status);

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

PRAGMA user_version = 2;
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
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_task ON worker_runs(task_id, started_at);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project_status ON worker_runs(project_id, status);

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
    let existing: Vec<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(blackboard_tasks)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (col, spec) in V2_TASK_COLUMNS {
        if !existing.iter().any(|c| c == col) {
            tx.execute_batch(&format!(
                "ALTER TABLE blackboard_tasks ADD COLUMN {col} {spec};"
            ))?;
        }
    }
    tx.execute("DELETE FROM bots WHERE role = 'human'", [])?;
    tx.execute_batch(V2_NEW_TABLES_SQL)?;
    tx.execute_batch("PRAGMA user_version = 2;")?;
    tx.commit()?;
    Ok(())
}
