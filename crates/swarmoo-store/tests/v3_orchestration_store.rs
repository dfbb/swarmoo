use std::collections::BTreeSet;
use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::json;
use swarmoo_core::{
    AuditLayer, AuditSnapshotRef, AuditVerdict, BlackboardTask, CompletionCriterion,
    DeterministicTruthLayer, DistilledContextLayer, DistillerStatus, EngineKind,
    GenerationHandoff, HandoffKind, InboxCategory, InboxItem, InboxScope, InboxStatus,
    LandingStatus, MilestoneExecutionMode, MilestoneRecord, MilestoneStatus, OrchestrationConfig,
    OrchestrationGenerationRecord, OrchestrationRunStatus, OrchestrationStrategy, PauseReason,
    ProposedRatchet, ProposedRatchetStatus, RatchetSpec, ReviewFinding, ReviewSeverity, RiskLane,
    ScopeLeaseRecord, SwarmBusKind, SwarmBusMessage, SwarmStallRecord, TaskExecutionMode,
    TaskStatus, WorkerRunRecord, WorkerRunRole, WorkerRunStatus,
};
use swarmoo_store::{OrchestrationRunRecord, SCHEMA_VERSION, SwarmooStore};
use tempfile::tempdir;

const LEGACY_V1_SQL: &str = r#"
CREATE TABLE projects (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, primary_repo_path TEXT NOT NULL,
    readonly_repos_json TEXT NOT NULL, safety_mode TEXT NOT NULL,
    jrpg_theme TEXT NOT NULL, template_source TEXT, config_json TEXT NOT NULL
);
CREATE TABLE bots (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, nickname TEXT NOT NULL,
    avatar_id TEXT NOT NULL, engine TEXT NOT NULL, role TEXT NOT NULL,
    model_slot TEXT NOT NULL, safety_mode TEXT, account_profile TEXT,
    mcp_enabled INTEGER NOT NULL, state TEXT NOT NULL, worktree_path TEXT,
    bare_profile INTEGER NOT NULL
);
CREATE TABLE chat_messages (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, channel_id TEXT NOT NULL,
    sender_bot_id TEXT NOT NULL, priority INTEGER NOT NULL,
    content TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE inbox_items (
    id TEXT PRIMARY KEY, scope TEXT NOT NULL, target_bot_id TEXT,
    project_id TEXT, category TEXT NOT NULL, status TEXT NOT NULL,
    payload_json TEXT NOT NULL, pow_evidence_json TEXT,
    priority INTEGER NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE blackboard_entries (
    namespace TEXT NOT NULL, key TEXT NOT NULL, version INTEGER NOT NULL,
    value_json TEXT NOT NULL, updated_by TEXT NOT NULL, updated_at INTEGER NOT NULL,
    PRIMARY KEY (namespace, key)
);
CREATE TABLE blackboard_tasks (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, swarm_id TEXT,
    title TEXT NOT NULL, deps_json TEXT NOT NULL, assignee_bot_id TEXT,
    reviewer_bot_id TEXT, branch TEXT, status TEXT NOT NULL,
    pow_status TEXT, pow_evidence_json TEXT, review_rounds INTEGER NOT NULL
);
CREATE TABLE event_queue (
    id TEXT PRIMARY KEY, dedup_key TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
    target_bot_id TEXT, priority INTEGER NOT NULL, payload_json TEXT NOT NULL,
    attempts INTEGER NOT NULL, next_retry_at INTEGER NOT NULL,
    status TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE memory_entries (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, tier TEXT NOT NULL,
    ref_key TEXT NOT NULL, content TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE VIRTUAL TABLE memory_fts USING fts5(
    entry_id UNINDEXED, project_id UNINDEXED, tier UNINDEXED, ref_key, content
);
CREATE TABLE cost_ledger (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, bot_id TEXT NOT NULL,
    role TEXT NOT NULL, engine TEXT NOT NULL, model_slot TEXT NOT NULL,
    duration_ms INTEGER NOT NULL, turns INTEGER NOT NULL,
    est_usage_json TEXT NOT NULL, reason TEXT NOT NULL, created_at INTEGER NOT NULL
);
INSERT INTO projects VALUES ('p1', 'Legacy', '/repo', '[]', 'tiered', 'office', NULL, '{}');
INSERT INTO bots VALUES ('b-human', 'p1', 'Human', 'h', 'claude_code', 'human', 'coder', NULL, NULL, 0, 'idle', NULL, 0);
INSERT INTO bots VALUES ('b-worker', 'p1', 'Cody', 'w', 'codex', 'worker', 'coder', NULL, NULL, 1, 'idle', NULL, 1);
INSERT INTO blackboard_entries VALUES ('project:p1', 'spec/arch', 2, '{"ok":true}', 'b-worker', 123);
INSERT INTO blackboard_tasks VALUES ('t-legacy', 'p1', NULL, 'Old task', '[]', 'b-worker', 'rev-old', 'main', 'pending', 'verified', '{}', 1);
"#;

const V2_SQL: &str = r#"
CREATE TABLE projects (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, primary_repo_path TEXT NOT NULL,
    readonly_repos_json TEXT NOT NULL, safety_mode TEXT NOT NULL,
    jrpg_theme TEXT NOT NULL, template_source TEXT, config_json TEXT NOT NULL
);
CREATE TABLE bots (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, nickname TEXT NOT NULL,
    avatar_id TEXT NOT NULL, engine TEXT NOT NULL, role TEXT NOT NULL,
    model_slot TEXT NOT NULL, safety_mode TEXT, account_profile TEXT,
    mcp_enabled INTEGER NOT NULL, state TEXT NOT NULL, worktree_path TEXT,
    bare_profile INTEGER NOT NULL
);
CREATE TABLE chat_messages (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, channel_id TEXT NOT NULL,
    sender_bot_id TEXT NOT NULL, priority INTEGER NOT NULL,
    content TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE inbox_items (
    id TEXT PRIMARY KEY, scope TEXT NOT NULL, target_bot_id TEXT,
    project_id TEXT, category TEXT NOT NULL, status TEXT NOT NULL,
    payload_json TEXT NOT NULL, pow_evidence_json TEXT,
    priority INTEGER NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE blackboard_entries (
    namespace TEXT NOT NULL, key TEXT NOT NULL, version INTEGER NOT NULL,
    value_json TEXT NOT NULL, updated_by TEXT NOT NULL, updated_at INTEGER NOT NULL,
    PRIMARY KEY (namespace, key)
);
CREATE TABLE blackboard_tasks (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, swarm_id TEXT,
    title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL, lane TEXT NOT NULL DEFAULT 'standard',
    execution_mode TEXT NOT NULL DEFAULT 'single',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    scenarios_json TEXT NOT NULL DEFAULT '[]',
    prompt_override TEXT, skill_ops_json TEXT NOT NULL DEFAULT '[]',
    ratchets_json TEXT NOT NULL DEFAULT '[]', spec_key TEXT,
    race_engines_json TEXT NOT NULL DEFAULT '[]',
    active_run_ids_json TEXT NOT NULL DEFAULT '[]',
    winner_run_id TEXT, resolved_bundle_hash TEXT,
    assignee_bot_id TEXT, branch TEXT, status TEXT NOT NULL,
    pow_status TEXT, pow_evidence_json TEXT,
    review_rounds INTEGER NOT NULL DEFAULT 0,
    ratchet_attempts INTEGER NOT NULL DEFAULT 0,
    review_reports_json TEXT NOT NULL DEFAULT '[]'
);
CREATE TABLE event_queue (
    id TEXT PRIMARY KEY, dedup_key TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
    target_bot_id TEXT, priority INTEGER NOT NULL, payload_json TEXT NOT NULL,
    attempts INTEGER NOT NULL, next_retry_at INTEGER NOT NULL,
    status TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE memory_entries (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, tier TEXT NOT NULL,
    ref_key TEXT NOT NULL, content TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE VIRTUAL TABLE memory_fts USING fts5(
    entry_id UNINDEXED, project_id UNINDEXED, tier UNINDEXED, ref_key, content
);
CREATE TABLE cost_ledger (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, bot_id TEXT NOT NULL,
    role TEXT NOT NULL, engine TEXT NOT NULL, model_slot TEXT NOT NULL,
    duration_ms INTEGER NOT NULL, turns INTEGER NOT NULL,
    est_usage_json TEXT NOT NULL, reason TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE worker_runs (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
    parent_run_id TEXT, attempt INTEGER NOT NULL, role TEXT NOT NULL,
    engine TEXT NOT NULL, model TEXT, effort TEXT, cli_session_id TEXT,
    worktree_path TEXT NOT NULL, branch TEXT, bundle_hash TEXT NOT NULL,
    read_only INTEGER NOT NULL, status TEXT NOT NULL, exit_code INTEGER,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    fallback_warning TEXT, error_summary TEXT,
    started_at INTEGER NOT NULL, finished_at INTEGER
);
CREATE TABLE scope_leases (
    lease_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL UNIQUE,
    holder_run_id TEXT NOT NULL, scope TEXT NOT NULL,
    write_allowlist_json TEXT NOT NULL, acquired_at INTEGER NOT NULL
);
CREATE TABLE capability_bindings (
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL DEFAULT '',
    scope_kind TEXT NOT NULL, scope_id TEXT NOT NULL,
    prompt_override TEXT, prompt_version_json TEXT NOT NULL,
    scenarios_json TEXT NOT NULL, skill_ops_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(project_id, scope_kind, scope_id)
);
CREATE TABLE skill_script_trust (
    skill_id TEXT NOT NULL, layer TEXT NOT NULL,
    scripts_tree_sha256 TEXT NOT NULL, trusted INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT NOT NULL, updated_at INTEGER NOT NULL,
    PRIMARY KEY (skill_id, layer)
);
CREATE TABLE skill_telemetry (
    skill_id TEXT PRIMARY KEY, hit_count INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER, last_caller_id TEXT
);
INSERT INTO projects VALUES ('p2', 'V2Proj', '/repo2', '[]', 'tiered', 'office', NULL, '{}');
INSERT INTO blackboard_tasks (
    id, project_id, title, deps_json, status
) VALUES ('t-v2', 'p2', 'Existing v2 task', '[]', 'pending');
INSERT INTO worker_runs (
    id, project_id, task_id, attempt, role, engine, worktree_path,
    bundle_hash, read_only, status, started_at
) VALUES ('w-v2', 'p2', 't-v2', 1, 'implementer', 'codex', '/wt', 'bh', 0, 'succeeded', 100);
PRAGMA user_version = 2;
"#;

fn table_names(conn: &Connection) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn table_columns(conn: &Connection, table: &str) -> Vec<(String, i64)> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    stmt.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn assert_v3_schema(conn: &Connection) {
    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, SCHEMA_VERSION);
    assert_eq!(user_version, 3);

    let tables = table_names(conn);
    for required in [
        "orchestration_runs",
        "orchestration_milestones",
        "orchestration_generations",
        "generation_handoffs",
        "audit_verdicts",
        "proposed_ratchets",
        "swarm_bus_messages",
        "swarm_bus_acks",
        "swarm_stall_records",
    ] {
        assert!(
            tables.iter().any(|t| t == required),
            "missing v3 table {required}; found {tables:?}"
        );
    }

    let run_cols = table_columns(conn, "orchestration_runs");
    for col in ["paused_from_status", "paused_cursor_json", "audit_config_version"] {
        assert!(run_cols.iter().any(|(n, _)| n == col), "missing orchestration_runs.{col}");
    }

    let ms_cols = table_columns(conn, "orchestration_milestones");
    let pk_cols: Vec<String> = ms_cols
        .iter()
        .filter(|(_, pk)| *pk > 0)
        .map(|(n, _)| n.clone())
        .collect();
    assert_eq!(pk_cols, vec!["run_id".to_string(), "id".to_string()]);

    let handoff_cols = table_columns(conn, "generation_handoffs");
    assert!(
        !handoff_cols.iter().any(|(n, _)| n == "rendered_md"),
        "generation_handoffs must not store rendered_md"
    );

    let verdict_cols = table_columns(conn, "audit_verdicts");
    for col in [
        "milestone_scope",
        "audited_diff_digest",
        "audited_base_commit_sha",
        "audit_config_version",
        "superseded",
    ] {
        assert!(verdict_cols.iter().any(|(n, _)| n == col), "missing audit_verdicts.{col}");
    }

    let task_cols = table_columns(conn, "blackboard_tasks");
    for col in ["orchestration_run_id", "milestone_id", "local_task_id", "criteria_json"] {
        assert!(task_cols.iter().any(|(n, _)| n == col), "missing blackboard_tasks.{col}");
    }

    let wr_cols = table_columns(conn, "worker_runs");
    for col in ["orchestration_run_id", "milestone_id", "generation"] {
        assert!(wr_cols.iter().any(|(n, _)| n == col), "missing worker_runs.{col}");
    }

    let handoff_idx_sql: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_handoffs_unique_rotation'",
            [],
            |r| r.get(0),
        )
        .expect("missing partial unique index idx_handoffs_unique_rotation");
    assert!(handoff_idx_sql.to_lowercase().contains("where handoff_kind != 'failover'"));
}

#[tokio::test]
async fn fresh_db_initializes_schema_v3_and_reopens_idempotently() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("fresh.db");
    {
        let _store = SwarmooStore::open(&db_path).expect("open fresh v3");
    }
    let conn = Connection::open(&db_path).unwrap();
    assert_v3_schema(&conn);

    // Re-open idempotently with zero schema mutation.
    let _reopened = SwarmooStore::open(&db_path).expect("reopen v3");
    assert_v3_schema(&conn);
}

#[tokio::test]
async fn upgrades_legacy_0_and_1_and_2_databases_to_v3_losslessly() {
    for (name, version) in [("legacy0.db", 0), ("legacy1.db", 1)] {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(name);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(LEGACY_V1_SQL).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};"))
                .unwrap();
        }
        let store = SwarmooStore::open(&db_path).expect("chained migration -> v3");
        let conn = Connection::open(&db_path).unwrap();
        assert_v3_schema(&conn);
        assert_eq!(store.list_bots(Some("p1")).unwrap().len(), 1);
        assert_eq!(
            store.get_blackboard("project:p1", "spec/arch").unwrap().unwrap().version,
            2
        );
        let task = store.get_task("t-legacy").unwrap().unwrap();
        assert_eq!(task.title, "Old task");
        assert!(task.orchestration_run_id.is_none());
        assert!(task.criteria.is_empty());
    }

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v2.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(V2_SQL).unwrap();
    }
    let store = SwarmooStore::open(&db_path).expect("upgrade v2 -> v3");
    let conn = Connection::open(&db_path).unwrap();
    assert_v3_schema(&conn);
    assert_eq!(store.get_project("p2").unwrap().unwrap().name, "V2Proj");
    assert_eq!(store.get_task("t-v2").unwrap().unwrap().title, "Existing v2 task");
    let wr = store.get_worker_run("w-v2").unwrap().unwrap();
    assert!(wr.orchestration_run_id.is_none());
    assert!(wr.milestone_id.is_none());
    assert!(wr.generation.is_none());
}

#[tokio::test]
async fn task_and_worker_run_persist_v3_orchestration_columns() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("cols.db")).unwrap();

    let task = BlackboardTask {
        id: "run-1:api".into(),
        project_id: "p1".into(),
        swarm_id: None,
        title: "API slice".into(),
        description: "desc".into(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "swarm:run-1:api".into(),
        write_allowlist: vec!["src/api.rs".into()],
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
        orchestration_run_id: Some("run-1".into()),
        milestone_id: Some("ms-1".into()),
        local_task_id: Some("api".into()),
        criteria: vec![
            CompletionCriterion::FileExists {
                path: "src/api.rs".into(),
            },
            CompletionCriterion::JsonPathEquals {
                path: "out.json".into(),
                pointer: "/ok".into(),
                expected: json!(true),
            },
        ],
    };
    store.upsert_task(task.clone()).await.unwrap();
    let loaded_task = store.get_task("run-1:api").unwrap().unwrap();
    assert_eq!(loaded_task.orchestration_run_id.as_deref(), Some("run-1"));
    assert_eq!(loaded_task.milestone_id.as_deref(), Some("ms-1"));
    assert_eq!(loaded_task.local_task_id.as_deref(), Some("api"));
    assert_eq!(loaded_task.criteria, task.criteria);

    let run = WorkerRunRecord {
        id: "wr-1".into(),
        project_id: "p1".into(),
        task_id: "run-1:api".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: None,
        effort: None,
        cli_session_id: None,
        worktree_path: PathBuf::from("/wt/api"),
        branch: None,
        bundle_hash: "bh".into(),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 1,
        output_tokens: 2,
        fallback_warning: None,
        error_summary: None,
        started_at: 10,
        finished_at: None,
        orchestration_run_id: Some("run-1".into()),
        milestone_id: Some("ms-1".into()),
        generation: Some(3),
    };
    store.upsert_worker_run(run).await.unwrap();
    let loaded_run = store.get_worker_run("wr-1").unwrap().unwrap();
    assert_eq!(loaded_run.orchestration_run_id.as_deref(), Some("run-1"));
    assert_eq!(loaded_run.milestone_id.as_deref(), Some("ms-1"));
    assert_eq!(loaded_run.generation, Some(3));
}

fn mk_orch_run(id: &str, project_id: &str, status: OrchestrationRunStatus) -> OrchestrationRunRecord {
    OrchestrationRunRecord {
        id: id.into(),
        project_id: project_id.into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: format!("Objective for {id}"),
        constraints: vec!["no secrets".into()],
        status,
        paused_from_status: Some(OrchestrationRunStatus::Auditing),
        paused_cursor_json: Some(json!({"milestone_id": "ms-goal-1", "attempt": 1})),
        pause_reason: Some(PauseReason::UserRequested),
        stop_reason: None,
        audit_config_version: 2,
        config: OrchestrationConfig::default(),
        branch: Some(format!("swarmoo/orch/{id}")),
        base_commit_sha: Some("a".repeat(40)),
        best_verified_commit_sha: None,
        landing_status: Some(LandingStatus::KeepBranch {
            branch: Some(format!("swarmoo/orch/{id}")),
        }),
        current_round: 1,
        current_generation: 1,
        consecutive_plateau_rounds: 0,
        last_diff_digest: Some("b".repeat(64)),
        total_input_tokens: 100,
        total_output_tokens: 50,
        created_at: 10,
        updated_at: 20,
        finished_at: None,
    }
}

fn mk_milestone(run_id: &str, id: &str, status: MilestoneStatus) -> MilestoneRecord {
    MilestoneRecord {
        run_id: run_id.into(),
        id: id.into(),
        seq_order: 1,
        title: format!("Milestone {id} for {run_id}"),
        description: "desc".into(),
        deps: vec![],
        execution_mode: MilestoneExecutionMode::SingleWorker,
        scope: format!("orch:{run_id}:{id}"),
        write_allowlist: vec!["src/**".into()],
        protected_paths: vec!["Cargo.lock".into()],
        allow_test_modification: false,
        required_audit_layers: vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance],
        criteria: vec![CompletionCriterion::CleanGitStatus],
        ratchet_ids: vec![],
        status,
        audit_attempts: 0,
        audit_base_commit_sha: Some("c".repeat(40)),
        checkpoint_commit_sha: None,
        worktree_path: Some(PathBuf::from(format!("/wt/{run_id}/{id}"))),
        updated_at: 20,
    }
}

fn mk_handoff(id: &str, run_id: &str, from: u32, to: u32, kind: HandoffKind) -> GenerationHandoff {
    GenerationHandoff {
        id: id.into(),
        run_id: run_id.into(),
        generation_from: from,
        generation_to: to,
        handoff_kind: kind,
        format_version: 1,
        truth: DeterministicTruthLayer {
            format_version: 1,
            run_id: run_id.into(),
            generation_from: from,
            generation_to: to,
            handoff_kind: kind,
            immutable_goal: format!("Objective for {run_id}"),
            hard_constraints: vec!["no secrets".into()],
            completed_milestone_ids: BTreeSet::new(),
            completed_task_ids: BTreeSet::new(),
            remaining_milestone_ids: BTreeSet::from(["ms-goal-1".into()]),
            remaining_task_ids: BTreeSet::new(),
            branch: Some(format!("swarmoo/orch/{run_id}")),
            base_commit_sha: Some("a".repeat(40)),
            head_commit_sha: None,
            checkpoint_commits: vec![],
            git_diff_stat: "1 file changed".into(),
            diff_digest: "d".repeat(64),
            ratchet_ledger: vec![],
            audit_ledger: vec![],
        },
        truth_sha256: "e".repeat(64),
        distilled: Some(DistilledContextLayer {
            key_decisions: vec!["use savepoints".into()],
            dead_ends: vec![],
            open_risks: vec![],
            recommended_next_action: Some("run audit".into()),
        }),
        distiller_status: if kind == HandoffKind::Failover {
            DistillerStatus::Skipped
        } else {
            DistillerStatus::Degraded {
                reason: "timeout".into(),
            }
        },
        created_at: 30,
    }
}

fn mk_task_with_orch(id: &str, status: TaskStatus, orch_id: Option<&str>) -> BlackboardTask {
    BlackboardTask {
        id: id.into(),
        project_id: "p1".into(),
        swarm_id: None,
        title: format!("Task {id}"),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: format!("scope:{id}"),
        write_allowlist: vec!["src/**".into()],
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
        status,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: orch_id.map(str::to_owned),
        milestone_id: orch_id.map(|_| "ms-goal-1".to_owned()),
        local_task_id: orch_id.map(|_| id.to_owned()),
        criteria: vec![],
    }
}

fn mk_wr_with_orch(
    id: &str,
    task_id: &str,
    status: WorkerRunStatus,
    orch_id: Option<&str>,
) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        project_id: "p1".into(),
        task_id: task_id.into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: None,
        effort: None,
        cli_session_id: None,
        worktree_path: PathBuf::from("/wt"),
        branch: None,
        bundle_hash: "bh".into(),
        read_only: false,
        status,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: None,
        error_summary: None,
        started_at: 10,
        finished_at: None,
        orchestration_run_id: orch_id.map(str::to_owned),
        milestone_id: orch_id.map(|_| "ms-goal-1".to_owned()),
        generation: orch_id.map(|_| 1),
    }
}

#[tokio::test]
async fn dual_goal_milestones_handoffs_verdicts_ratchets_stalls_and_detail_coexist() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("orch.db")).unwrap();

    let run_a = mk_orch_run("run-a", "p1", OrchestrationRunStatus::Running);
    let run_b = mk_orch_run("run-b", "p1", OrchestrationRunStatus::Paused);
    store.upsert_orchestration_run(run_a.clone()).await.unwrap();
    store.upsert_orchestration_run(run_b.clone()).await.unwrap();

    // Two concurrent Goal runs both use milestone id "ms-goal-1" without colliding.
    let ms_a = mk_milestone("run-a", "ms-goal-1", MilestoneStatus::Completed);
    let ms_b = mk_milestone("run-b", "ms-goal-1", MilestoneStatus::Running);
    store.upsert_orchestration_milestone(ms_a.clone()).await.unwrap();
    store.upsert_orchestration_milestone(ms_b.clone()).await.unwrap();
    assert_eq!(
        store.get_orchestration_milestone("run-a", "ms-goal-1").unwrap().unwrap().status,
        MilestoneStatus::Completed
    );
    assert_eq!(
        store.get_orchestration_milestone("run-b", "ms-goal-1").unwrap().unwrap().status,
        MilestoneStatus::Running
    );

    let summaries = store
        .list_orchestration_run_summaries(Some("p1"), None, None)
        .unwrap();
    assert_eq!(summaries.len(), 2);
    let sum_a = summaries.iter().find(|s| s.id == "run-a").unwrap();
    assert_eq!(sum_a.milestones_completed, 1);
    assert_eq!(sum_a.milestones_total, 1);
    assert_eq!(sum_a.paused_from_status, Some(OrchestrationRunStatus::Auditing));

    // Generation + rotation handoff + multiple failover handoffs for the same generation_to.
    store
        .upsert_orchestration_generation(OrchestrationGenerationRecord {
            run_id: "run-a".into(),
            generation: 1,
            milestone_id: Some("ms-goal-1".into()),
            trigger_reason: "initial".into(),
            turns_executed: 4,
            no_progress_streak: 0,
            input_tokens: 100,
            output_tokens: 50,
            started_at: 10,
            ended_at: None,
        })
        .await
        .unwrap();
    let rot = mk_handoff("h-rot", "run-a", 1, 2, HandoffKind::GenerationRotation);
    let fo1 = mk_handoff("h-fo1", "run-a", 1, 2, HandoffKind::Failover);
    let fo2 = mk_handoff("h-fo2", "run-a", 1, 2, HandoffKind::Failover);
    store.insert_generation_handoff(rot.clone()).await.unwrap();
    store.insert_generation_handoff(fo1).await.unwrap();
    store.insert_generation_handoff(fo2).await.unwrap();

    // Duplicate non-failover handoff for (run_id, generation_to) MUST fail.
    let dup_rot = mk_handoff("h-rot-dup", "run-a", 1, 2, HandoffKind::MilestoneCheckpoint);
    assert!(store.insert_generation_handoff(dup_rot).await.is_err());

    // Failovers are excluded from rotation recovery queries.
    let latest_rot = store.get_latest_rotation_handoff("run-a").unwrap().unwrap();
    assert_eq!(latest_rot.id, "h-rot");
    assert_eq!(latest_rot.distiller_status, rot.distiller_status);
    assert_eq!(
        store.get_rotation_handoff_for_generation("run-a", 2).unwrap().unwrap().id,
        "h-rot"
    );
    assert_eq!(store.list_generation_handoffs("run-a", false).unwrap().len(), 1);
    assert_eq!(store.list_generation_handoffs("run-a", true).unwrap().len(), 3);

    // Audit verdicts + supersede filtering.
    let verdict = AuditVerdict {
        id: "v-1".into(),
        run_id: "run-a".into(),
        milestone_scope: "ms-goal-1".into(),
        audit_attempt: 1,
        layer: AuditLayer::SpecConformance,
        snapshot: AuditSnapshotRef {
            audited_diff_digest: "f".repeat(64),
            audited_base_commit_sha: Some("a".repeat(40)),
            audit_config_version: 2,
        },
        superseded: false,
        auditor_run_id: Some("wr-aud".into()),
        auditor_engine: Some(EngineKind::ClaudeCode),
        approved: false,
        winner_candidate: None,
        summary: "missing check".into(),
        findings: vec![ReviewFinding {
            severity: ReviewSeverity::Blocker,
            file: Some("src/lib.rs".into()),
            line: Some(12),
            rationale: "unchecked input".into(),
            adjudication: None,
            adjudication_note: None,
        }],
        evidence_json: json!({"ok": false}),
        created_at: 40,
    };
    store.upsert_audit_verdict(verdict.clone()).await.unwrap();
    assert_eq!(store.list_audit_verdicts("run-a", Some("ms-goal-1"), false).unwrap().len(), 1);
    assert_eq!(store.supersede_audit_verdicts("run-a", "ms-goal-1", Some(1)).await.unwrap(), 1);
    assert!(store.list_audit_verdicts("run-a", Some("ms-goal-1"), false).unwrap().is_empty());
    assert_eq!(store.list_audit_verdicts("run-a", Some("ms-goal-1"), true).unwrap().len(), 1);

    // Proposed ratchets + stall records.
    store
        .upsert_proposed_ratchet(ProposedRatchet {
            id: "pr-1".into(),
            run_id: "run-a".into(),
            milestone_id: Some("ms-goal-1".into()),
            proposed_by_run_id: "wr-plan".into(),
            ratchet: RatchetSpec {
                id: "r1".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                working_subdir: None,
                timeout_secs: 60,
            },
            rationale: "verify".into(),
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: None,
            resolved_by: None,
            resolved_at: None,
            created_at: 50,
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .list_proposed_ratchets("run-a", Some(ProposedRatchetStatus::PendingApproval))
            .unwrap()
            .len(),
        1
    );

    store
        .upsert_swarm_stall_record(SwarmStallRecord {
            fingerprint: "fp-1".into(),
            run_id: "run-a".into(),
            stall_kind: "unanswered_mention".into(),
            target_id: "api".into(),
            trigger_ref: "seq:1".into(),
            nudge_count: 1,
            last_nudged_at: Some(60),
            escalated: false,
        })
        .await
        .unwrap();
    assert_eq!(store.list_swarm_stall_records("run-a", Some(false)).unwrap().len(), 1);
    assert!(store.delete_swarm_stall_record("fp-1").await.unwrap());
    assert!(store.get_swarm_stall_record("fp-1").unwrap().is_none());

    // Worker run and task filtering by orchestration_run_id.
    store
        .upsert_task(mk_task_with_orch("run-a:t1", TaskStatus::InProgress, Some("run-a")))
        .await
        .unwrap();
    store
        .upsert_task(mk_task_with_orch("run-b:t1", TaskStatus::Pending, Some("run-b")))
        .await
        .unwrap();
    store
        .upsert_worker_run(mk_wr_with_orch("wr-a", "run-a:t1", WorkerRunStatus::Running, Some("run-a")))
        .await
        .unwrap();
    store
        .upsert_worker_run(mk_wr_with_orch("wr-b", "run-b:t1", WorkerRunStatus::Running, Some("run-b")))
        .await
        .unwrap();
    assert_eq!(store.list_tasks_by_orchestration("run-a", Some("ms-goal-1")).unwrap().len(), 1);
    assert_eq!(
        store
            .list_worker_runs_filtered(None, None, Some("run-a"), None, None)
            .unwrap()
            .len(),
        1
    );

    let detail = store
        .get_orchestration_run_detail("run-a", Some(PathBuf::from("/ext/run-a")))
        .unwrap()
        .unwrap();
    assert_eq!(detail.milestones.len(), 1);
    assert_eq!(detail.generations.len(), 1);
    assert_eq!(detail.latest_handoff.as_ref().unwrap().id, "h-rot");
    assert_eq!(detail.audit_verdicts.len(), 1);
    assert_eq!(detail.proposed_ratchets.len(), 1);
    assert_eq!(detail.worker_runs.len(), 1);
    assert_eq!(detail.external_artifacts_dir, Some(PathBuf::from("/ext/run-a")));
}

#[tokio::test]
async fn reconcile_preserves_non_terminal_orchestration_rows_and_cleans_terminal_and_standalone() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("reconcile.db")).unwrap();

    // Non-terminal run (Running) vs terminal run (Completed).
    store
        .upsert_orchestration_run(mk_orch_run("run-live", "p1", OrchestrationRunStatus::Running))
        .await
        .unwrap();
    store
        .upsert_orchestration_run(mk_orch_run("run-done", "p1", OrchestrationRunStatus::Completed))
        .await
        .unwrap();

    store
        .upsert_task(mk_task_with_orch("t-live", TaskStatus::InProgress, Some("run-live")))
        .await
        .unwrap();
    store
        .upsert_task(mk_task_with_orch("t-done-orch", TaskStatus::InProgress, Some("run-done")))
        .await
        .unwrap();
    store
        .upsert_task(mk_task_with_orch("t-solo", TaskStatus::InProgress, None))
        .await
        .unwrap();

    store
        .upsert_worker_run(mk_wr_with_orch("wr-live", "t-live", WorkerRunStatus::Running, Some("run-live")))
        .await
        .unwrap();
    store
        .upsert_worker_run(mk_wr_with_orch("wr-done-orch", "t-done-orch", WorkerRunStatus::Running, Some("run-done")))
        .await
        .unwrap();
    store
        .upsert_worker_run(mk_wr_with_orch("wr-solo", "t-solo", WorkerRunStatus::Running, None))
        .await
        .unwrap();

    for (lease_id, task_id, holder) in [
        ("l-live-task", "t-live", "wr-live"),
        ("l-live-ms", "run-live:ms-goal-1", "wr-live"),
        ("l-done-orch", "t-done-orch", "wr-done-orch"),
        ("l-solo", "t-solo", "wr-solo"),
    ] {
        store
            .acquire_scope_lease(ScopeLeaseRecord {
                lease_id: lease_id.into(),
                project_id: "p1".into(),
                task_id: task_id.into(),
                holder_run_id: holder.into(),
                scope: lease_id.into(),
                write_allowlist: vec!["src/**".into()],
                acquired_at: 10,
            })
            .await
            .unwrap();
    }

    let report = store.reconcile_crashed_runs_and_leases(500).await.unwrap();
    assert_eq!(report.failed_runs, 2);
    assert_eq!(report.reset_tasks, 2);
    assert_eq!(report.released_leases, 2);

    // Non-terminal orchestration rows are completely preserved.
    assert_eq!(store.get_task("t-live").unwrap().unwrap().status, TaskStatus::InProgress);
    assert_eq!(store.get_worker_run("wr-live").unwrap().unwrap().status, WorkerRunStatus::Running);
    assert!(store.get_scope_lease_by_task("t-live").unwrap().is_some());
    assert!(store.get_scope_lease_by_task("run-live:ms-goal-1").unwrap().is_some());

    // Terminal orchestration and standalone rows are cleaned up normally.
    assert_eq!(store.get_task("t-done-orch").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(store.get_task("t-solo").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(store.get_worker_run("wr-done-orch").unwrap().unwrap().status, WorkerRunStatus::Failed);
    assert_eq!(store.get_worker_run("wr-solo").unwrap().unwrap().status, WorkerRunStatus::Failed);
    assert!(store.get_scope_lease_by_task("t-done-orch").unwrap().is_none());
    assert!(store.get_scope_lease_by_task("t-solo").unwrap().is_none());
}

fn mk_inbox_item(id: &str, project_id: &str, category: InboxCategory) -> InboxItem {
    InboxItem {
        id: id.into(),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some(project_id.into()),
        category,
        status: InboxStatus::Pending,
        payload_json: r#"{"kind":"approval"}"#.into(),
        pow_evidence_json: None,
        priority: 10,
        created_at: 10,
    }
}

#[tokio::test]
async fn atomic_compound_operations_commit_together_and_roll_back_on_error() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("compound.db")).unwrap();

    store
        .upsert_orchestration_run(mk_orch_run(
            "run-c",
            "p1",
            OrchestrationRunStatus::AwaitingPlanApproval,
        ))
        .await
        .unwrap();
    store
        .insert_inbox_item(mk_inbox_item("ib-plan", "p1", InboxCategory::Approval))
        .await
        .unwrap();

    // 1. Plan approval + Inbox resolution: missing inbox item rolls back milestones & status.
    let ms1 = mk_milestone("run-c", "ms-1", MilestoneStatus::Pending);
    assert!(
        store
            .approve_plan_and_resolve_inbox(
                "run-c",
                vec![ms1.clone()],
                OrchestrationRunStatus::Running,
                true,
                Some("missing-inbox".into()),
                InboxStatus::Approved,
                None,
                100,
            )
            .await
            .is_err()
    );
    assert!(store.get_orchestration_milestone("run-c", "ms-1").unwrap().is_none());
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().status,
        OrchestrationRunStatus::AwaitingPlanApproval
    );
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().audit_config_version,
        2
    );

    let resolved_plan_ib = store
        .approve_plan_and_resolve_inbox(
            "run-c",
            vec![ms1],
            OrchestrationRunStatus::Running,
            true,
            Some("ib-plan".into()),
            InboxStatus::Approved,
            Some("looks good".into()),
            101,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved_plan_ib.status, InboxStatus::Approved);
    assert!(store.get_orchestration_milestone("run-c", "ms-1").unwrap().is_some());
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().status,
        OrchestrationRunStatus::Running
    );
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().audit_config_version,
        3
    );

    // 2. Verdict + milestone status: missing milestone rolls back verdict insert.
    let mk_verdict = |id: &str, approved: bool| AuditVerdict {
        id: id.into(),
        run_id: "run-c".into(),
        milestone_scope: "ms-1".into(),
        audit_attempt: 1,
        layer: AuditLayer::DeterministicRatchet,
        snapshot: AuditSnapshotRef {
            audited_diff_digest: "1".repeat(64),
            audited_base_commit_sha: Some("2".repeat(40)),
            audit_config_version: 3,
        },
        superseded: false,
        auditor_run_id: None,
        auditor_engine: None,
        approved,
        winner_candidate: None,
        summary: "l1 ok".into(),
        findings: vec![],
        evidence_json: json!({}),
        created_at: 110,
    };
    assert!(
        store
            .record_audit_verdict_and_update_milestone(
                mk_verdict("v-bad-ms", true),
                "no-such-ms",
                MilestoneStatus::Completed,
                Some(1),
                Some("3".repeat(40)),
                110,
            )
            .await
            .is_err()
    );
    assert!(store.get_audit_verdict("v-bad-ms").unwrap().is_none());

    store
        .record_audit_verdict_and_update_milestone(
            mk_verdict("v-ok", true),
            "ms-1",
            MilestoneStatus::Completed,
            Some(1),
            Some("3".repeat(40)),
            111,
        )
        .await
        .unwrap();
    let ms1_done = store.get_orchestration_milestone("run-c", "ms-1").unwrap().unwrap();
    assert_eq!(ms1_done.status, MilestoneStatus::Completed);
    assert_eq!(ms1_done.audit_attempts, 1);
    assert_eq!(ms1_done.checkpoint_commit_sha.as_deref(), Some("3".repeat(40).as_str()));
    assert!(store.get_audit_verdict("v-ok").unwrap().is_some());

    // 3. Proposed ratchet approval + Inbox resolution: missing inbox rolls back ratchet & bump.
    store
        .upsert_proposed_ratchet(ProposedRatchet {
            id: "pr-bad".into(),
            run_id: "run-c".into(),
            milestone_id: Some("ms-1".into()),
            proposed_by_run_id: "wr-p".into(),
            ratchet: RatchetSpec {
                id: "r-bad".into(),
                command: "cargo".into(),
                args: vec!["check".into()],
                working_subdir: None,
                timeout_secs: 60,
            },
            rationale: "safety".into(),
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: Some("missing-ib".into()),
            resolved_by: None,
            resolved_at: None,
            created_at: 120,
        })
        .await
        .unwrap();
    assert!(
        store
            .resolve_proposed_ratchet_and_inbox(
                "pr-bad",
                ProposedRatchetStatus::Approved,
                "human",
                121,
                true,
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.get_proposed_ratchet("pr-bad").unwrap().unwrap().status,
        ProposedRatchetStatus::PendingApproval
    );
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().audit_config_version,
        3
    );

    store
        .insert_inbox_item(mk_inbox_item("ib-ratchet", "p1", InboxCategory::Approval))
        .await
        .unwrap();
    store
        .upsert_proposed_ratchet(ProposedRatchet {
            id: "pr-ok".into(),
            run_id: "run-c".into(),
            milestone_id: Some("ms-1".into()),
            proposed_by_run_id: "wr-p".into(),
            ratchet: RatchetSpec {
                id: "r-ok".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                working_subdir: None,
                timeout_secs: 60,
            },
            rationale: "safety".into(),
            status: ProposedRatchetStatus::PendingApproval,
            inbox_item_id: Some("ib-ratchet".into()),
            resolved_by: None,
            resolved_at: None,
            created_at: 122,
        })
        .await
        .unwrap();
    let (ratchet_done, ib_done) = store
        .resolve_proposed_ratchet_and_inbox(
            "pr-ok",
            ProposedRatchetStatus::Approved,
            "human",
            123,
            true,
            Some("approved".into()),
        )
        .await
        .unwrap();
    assert_eq!(ratchet_done.status, ProposedRatchetStatus::Approved);
    assert_eq!(ib_done.unwrap().status, InboxStatus::Approved);
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().audit_config_version,
        4
    );

    // 4. Generation handoff + generation record transition + duplicate rollback.
    store
        .upsert_orchestration_generation(OrchestrationGenerationRecord {
            run_id: "run-c".into(),
            generation: 1,
            milestone_id: Some("ms-1".into()),
            trigger_reason: "initial".into(),
            turns_executed: 5,
            no_progress_streak: 0,
            input_tokens: 10,
            output_tokens: 20,
            started_at: 10,
            ended_at: None,
        })
        .await
        .unwrap();
    let gen2 = OrchestrationGenerationRecord {
        run_id: "run-c".into(),
        generation: 2,
        milestone_id: None,
        trigger_reason: "milestone_checkpoint".into(),
        turns_executed: 0,
        no_progress_streak: 0,
        input_tokens: 0,
        output_tokens: 0,
        started_at: 130,
        ended_at: None,
    };
    store
        .commit_generation_handoff_and_transition(
            mk_handoff("hc-1", "run-c", 1, 2, HandoffKind::GenerationRotation),
            Some(130),
            Some(gen2.clone()),
            Some(OrchestrationRunStatus::Running),
            130,
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_orchestration_generation("run-c", 1).unwrap().unwrap().ended_at,
        Some(130)
    );
    assert!(store.get_orchestration_generation("run-c", 2).unwrap().is_some());
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().current_generation,
        2
    );

    // Duplicate non-failover handoff for gen 2 rolls back ended_at & gen3 & current_generation.
    let gen3 = OrchestrationGenerationRecord {
        generation: 3,
        ..gen2
    };
    assert!(
        store
            .commit_generation_handoff_and_transition(
                mk_handoff("hc-dup", "run-c", 1, 2, HandoffKind::MilestoneCheckpoint),
                Some(999),
                Some(gen3),
                Some(OrchestrationRunStatus::Paused),
                131,
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.get_orchestration_generation("run-c", 1).unwrap().unwrap().ended_at,
        Some(130)
    );
    assert!(store.get_orchestration_generation("run-c", 3).unwrap().is_none());
    assert_eq!(
        store.get_orchestration_run("run-c").unwrap().unwrap().current_generation,
        2
    );
}

#[tokio::test]
async fn swarm_bus_assigns_monotonic_seq_per_run_records_implicit_ack_and_rolls_back_bad_reply() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("bus.db")).unwrap();

    let mk_msg = |run_id: &str, sender: &str, kind: SwarmBusKind, reply_to: Option<u64>, content: &str| {
        SwarmBusMessage {
            run_id: run_id.into(),
            seq: 999, // caller value MUST be ignored
            channel: "general".into(),
            sender_id: sender.into(),
            kind,
            content: content.into(),
            mentions: vec!["worker-b".into()],
            reply_to_seq: reply_to,
            requires_ack: kind.default_requires_ack(),
            acked_by: vec![],
            created_at: 200,
        }
    };

    let m1 = store
        .append_swarm_bus_message(mk_msg("run-1", "daemon", SwarmBusKind::Assign, None, "start"))
        .await
        .unwrap();
    let other_m1 = store
        .append_swarm_bus_message(mk_msg("run-2", "daemon", SwarmBusKind::Assign, None, "other"))
        .await
        .unwrap();
    assert_eq!(m1.seq, 1);
    assert_eq!(other_m1.seq, 1);

    // Invalid reply_to_seq fails and rolls back message insert without burning seq.
    assert!(
        store
            .append_swarm_bus_message(mk_msg(
                "run-1",
                "worker-b",
                SwarmBusKind::Progress,
                Some(42),
                "bad reply",
            ))
            .await
            .is_err()
    );

    let m2 = store
        .append_swarm_bus_message(mk_msg(
            "run-1",
            "worker-b",
            SwarmBusKind::Progress,
            Some(1),
            "on it",
        ))
        .await
        .unwrap();
    assert_eq!(m2.seq, 2);

    // Explicit ack idempotency.
    assert!(store.ack_swarm_bus_message("run-1", 2, "daemon", 205).await.unwrap());
    assert!(!store.ack_swarm_bus_message("run-1", 2, "daemon", 206).await.unwrap());

    let msgs = store
        .list_swarm_bus_messages("run-1", Some("general"), None, None)
        .unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].acked_by.len(), 1);
    assert_eq!(msgs[0].acked_by[0].actor_id, "worker-b");
    assert_eq!(msgs[1].acked_by.len(), 1);
    assert_eq!(msgs[1].acked_by[0].actor_id, "daemon");

    let after1 = store
        .list_swarm_bus_messages("run-1", None, Some(1), None)
        .unwrap();
    assert_eq!(after1.len(), 1);
    assert_eq!(after1[0].seq, 2);

    // Swarm Bus never pollutes project chat_messages.
    assert!(store.list_chat_messages("p1", "general", 50).unwrap().is_empty());
}
