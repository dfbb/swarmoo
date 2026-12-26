pub const SCHEMA_VERSION: i32 = 1;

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
    deps_json TEXT NOT NULL,
    assignee_bot_id TEXT,
    reviewer_bot_id TEXT,
    branch TEXT,
    status TEXT NOT NULL,
    pow_status TEXT,
    pow_evidence_json TEXT,
    review_rounds INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tasks_project ON blackboard_tasks(project_id);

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

PRAGMA user_version = 1;
"#;
