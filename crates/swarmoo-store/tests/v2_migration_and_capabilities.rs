use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BlackboardTask, BotRole, CapabilityBinding, EngineKind,
    RiskLane, ScopeLeaseRecord, SkillActivationMode, SkillBindingEntry, SkillScriptTrust,
    TaskExecutionMode, TaskStatus, VersionPin, WorkerRunRecord, WorkerRunRole, WorkerRunStatus,
};
use swarmoo_store::SwarmooStore;
use tempfile::tempdir;

fn mk_task(id: &str, project_id: &str, lane: RiskLane, status: TaskStatus) -> BlackboardTask {
    BlackboardTask {
        id: id.into(),
        project_id: project_id.into(),
        swarm_id: None,
        title: format!("Task {id}"),
        description: String::new(),
        deps: vec![],
        lane,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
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
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    }
}

fn mk_run(id: &str, project_id: &str, task_id: &str, status: WorkerRunStatus, sid: Option<&str>) -> WorkerRunRecord {
    WorkerRunRecord {
        id: id.into(),
        project_id: project_id.into(),
        task_id: task_id.into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: Some("gpt-6.2-sol".into()),
        effort: Some("low".into()),
        cli_session_id: sid.map(str::to_owned),
        worktree_path: PathBuf::from("/wt/task"),
        branch: Some("feat/task".into()),
        bundle_hash: "bundle-1".into(),
        read_only: false,
        status,
        exit_code: None,
        input_tokens: 10,
        output_tokens: 20,
        fallback_warning: None,
        error_summary: None,
        started_at: 100,
        finished_at: None,
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    }
}

#[tokio::test]
async fn migrates_real_v1_sqlite_fixture_to_v2_and_purges_human_bot() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy_v1.db");

    // Seed a real v1 database with bots (incl. legacy 'human'), task, and blackboard entry.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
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
            PRAGMA user_version = 1;
            "#,
        )
        .unwrap();
    }

    let store = SwarmooStore::open(&db_path).expect("migrate v1 -> v2 -> v3");
    let conn = Connection::open(&db_path).unwrap();
    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, 3);

    // Legacy 'human' bot row is purged; valid worker remains.
    let bots = store.list_bots(Some("p1")).unwrap();
    assert_eq!(bots.len(), 1);
    assert_eq!(bots[0].id, "b-worker");
    assert_eq!(bots[0].role, BotRole::Worker);

    // Blackboard entry preserved losslessly.
    let bb = store.get_blackboard("project:p1", "spec/arch").unwrap().unwrap();
    assert_eq!(bb.version, 2);
    assert_eq!(bb.value_json, r#"{"ok":true}"#);

    // Legacy task upgraded with v2 defaults.
    let task = store.get_task("t-legacy").unwrap().unwrap();
    assert_eq!(task.title, "Old task");
    assert_eq!(task.lane, RiskLane::Standard);
    assert_eq!(task.execution_mode, TaskExecutionMode::Single);
    assert_eq!(task.scope, "repo-root");
    assert_eq!(task.review_rounds, 1);
    assert_eq!(task.ratchet_attempts, 0);
    assert!(task.review_reports.is_empty());
}

#[tokio::test]
async fn capability_bindings_enforce_global_uniqueness_and_telemetry_and_trust_work() {
    let dir = tempdir().unwrap();
    let store = Arc::new(SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap());

    // Two upserts for Global scope with different IDs must overwrite (NOT duplicate).
    let b1 = store
        .upsert_capability_binding(CapabilityBinding {
            id: "bind-g1".into(),
            project_id: "".into(),
            scope: BindingScope::Global,
            prompt_override: Some("worker".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec!["bugfix-fast".into()],
            skill_ops: vec![],
            updated_at: 10,
        })
        .await
        .unwrap();
    let b2 = store
        .upsert_capability_binding(CapabilityBinding {
            id: "bind-g2".into(),
            project_id: "".into(),
            scope: BindingScope::Global,
            prompt_override: Some("worker".into()),
            prompt_version: VersionPin::Pinned(2),
            scenarios: vec!["feature-standard".into()],
            skill_ops: vec![SkillBindingEntry {
                skill_id: "tdd-seam".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::Always,
                    version: VersionPin::Latest,
                },
            }],
            updated_at: 20,
        })
        .await
        .unwrap();
    assert_eq!(b1.id, b2.id);
    assert_eq!(b2.scenarios, vec!["feature-standard"]);
    assert_eq!(b2.prompt_version, VersionPin::Pinned(2));

    // Project-scoped bindings remain isolated while global stays visible.
    store
        .upsert_capability_binding(CapabilityBinding {
            id: "bind-p1".into(),
            project_id: "p1".into(),
            scope: BindingScope::Project("p1".into()),
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![],
            updated_at: 21,
        })
        .await
        .unwrap();
    store
        .upsert_capability_binding(CapabilityBinding {
            id: "bind-p2".into(),
            project_id: "p2".into(),
            scope: BindingScope::Project("p2".into()),
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![],
            updated_at: 22,
        })
        .await
        .unwrap();

    let all = store.list_capability_bindings(None).unwrap();
    assert_eq!(all.len(), 3);
    let p1_view = store.list_capability_bindings(Some("p1")).unwrap();
    assert_eq!(p1_view.len(), 2);
    assert!(p1_view.iter().any(|b| b.project_id.is_empty()));
    assert!(p1_view.iter().any(|b| b.project_id == "p1"));
    assert!(store.delete_capability_binding("bind-p2").await.unwrap());
    assert_eq!(store.list_capability_bindings(None).unwrap().len(), 2);

    // Skill script trust: digest mismatch invalidates Trusted back to Untrusted.
    assert_eq!(
        store
            .effective_skill_script_trust("ext", AssetLayer::Global, "sha-v1")
            .unwrap(),
        SkillScriptTrust::Untrusted
    );
    store
        .set_skill_script_trust("ext", AssetLayer::Global, "sha-v1", true, "human", 100)
        .await
        .unwrap();
    assert_eq!(
        store
            .effective_skill_script_trust("ext", AssetLayer::Global, "sha-v1")
            .unwrap(),
        SkillScriptTrust::Trusted
    );
    assert_eq!(
        store
            .effective_skill_script_trust("ext", AssetLayer::Global, "sha-v2-tampered")
            .unwrap(),
        SkillScriptTrust::Untrusted
    );
    assert_eq!(store.list_skill_script_trust().unwrap().len(), 1);

    // Concurrent atomic skill_telemetry increments.
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let s = Arc::clone(&store);
            tokio::spawn(async move {
                s.record_skill_hit("tdd-seam", Some(format!("run-{}", i % 2)), 1000 + i)
                    .await
                    .unwrap()
            })
        })
        .collect();
    for h in handles {
        h.await.unwrap();
    }
    let tel = store.get_skill_telemetry("tdd-seam").unwrap().unwrap();
    assert_eq!(tel.hit_count, 16);
    assert_eq!(store.list_skill_telemetry(Some("tdd-seam"), None).unwrap().len(), 1);
}

#[tokio::test]
async fn worker_runs_scope_leases_filtered_tasks_and_crash_reconciliation() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let t_done = mk_task("t-done", "p1", RiskLane::Fast, TaskStatus::Done);
    let t_inflight = mk_task("t-run", "p1", RiskLane::Standard, TaskStatus::InProgress);
    let t_review = mk_task("t-rev", "p1", RiskLane::Full, TaskStatus::Reviewing);
    let t_blocked = mk_task("t-blk", "p1", RiskLane::Full, TaskStatus::Blocked);
    for t in [t_done, t_inflight, t_review, t_blocked] {
        store.upsert_task(t).await.unwrap();
    }

    // Active-first ordering + lane/limit filtering.
    let active_first = store
        .list_tasks_filtered(Some("p1"), None, None, None, None)
        .unwrap();
    assert_eq!(active_first.last().unwrap().id, "t-done");
    let full_only = store
        .list_tasks_filtered(Some("p1"), None, Some(RiskLane::Full), None, None)
        .unwrap();
    assert_eq!(full_only.len(), 2);
    let limited = store
        .list_tasks_filtered(Some("p1"), None, None, None, Some(2))
        .unwrap();
    assert_eq!(limited.len(), 2);

    // WorkerRun & ScopeLease CRUD.
    let run_active = mk_run("run-1", "p1", "t-run", WorkerRunStatus::Running, Some("sid-abc"));
    let run_queued = mk_run("run-2", "p1", "t-rev", WorkerRunStatus::Queued, None);
    let run_done = mk_run("run-3", "p1", "t-done", WorkerRunStatus::Succeeded, Some("sid-done"));
    store.upsert_worker_run(run_active).await.unwrap();
    store.upsert_worker_run(run_queued).await.unwrap();
    store.upsert_worker_run(run_done).await.unwrap();
    assert_eq!(
        store.list_worker_runs(Some("p1"), None, Some(WorkerRunStatus::Running), None).unwrap().len(),
        1
    );

    store
        .acquire_scope_lease(ScopeLeaseRecord {
            lease_id: "lease-1".into(),
            project_id: "p1".into(),
            task_id: "t-run".into(),
            holder_run_id: "run-1".into(),
            scope: "core".into(),
            write_allowlist: vec!["crates/swarmoo-core/**".into()],
            acquired_at: 100,
        })
        .await
        .unwrap();
    assert_eq!(store.list_scope_leases(Some("p1")).unwrap().len(), 1);
    assert!(store.get_scope_lease_by_task("t-run").unwrap().is_some());

    // Crash reconciliation fails active runs (keeping cli_session_id), drops leases,
    // resets in-flight tasks to pending, and leaves done/blocked untouched.
    let report = store.reconcile_crashed_runs_and_leases(999).await.unwrap();
    assert_eq!(report.failed_runs, 2);
    assert_eq!(report.released_leases, 1);
    assert_eq!(report.reset_tasks, 2);

    let r1 = store.get_worker_run("run-1").unwrap().unwrap();
    assert_eq!(r1.status, WorkerRunStatus::Failed);
    assert_eq!(r1.error_summary.as_deref(), Some("daemon_restarted"));
    assert_eq!(r1.cli_session_id.as_deref(), Some("sid-abc"));
    assert_eq!(r1.finished_at, Some(999));

    let r3 = store.get_worker_run("run-3").unwrap().unwrap();
    assert_eq!(r3.status, WorkerRunStatus::Succeeded);

    assert!(store.list_scope_leases(None).unwrap().is_empty());
    assert_eq!(store.get_task("t-run").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(store.get_task("t-rev").unwrap().unwrap().status, TaskStatus::Pending);
    assert_eq!(store.get_task("t-done").unwrap().unwrap().status, TaskStatus::Done);
    assert_eq!(store.get_task("t-blk").unwrap().unwrap().status, TaskStatus::Blocked);

    // ReadyForReview and Rework tasks MUST retain both status and scope_leases across restart.
    let mut t_ready = store.get_task("t-run").unwrap().unwrap();
    t_ready.id = "t-ready".into();
    t_ready.status = TaskStatus::ReadyForReview;
    store.upsert_task(t_ready).await.unwrap();

    let mut t_rework = store.get_task("t-run").unwrap().unwrap();
    t_rework.id = "t-rework".into();
    t_rework.status = TaskStatus::Rework;
    store.upsert_task(t_rework).await.unwrap();

    store
        .acquire_scope_lease(ScopeLeaseRecord {
            lease_id: "lease-ready".into(),
            project_id: "p1".into(),
            task_id: "t-ready".into(),
            holder_run_id: "run-done".into(),
            scope: "ready-scope".into(),
            write_allowlist: vec!["src/a.rs".into()],
            acquired_at: 200,
        })
        .await
        .unwrap();
    store
        .acquire_scope_lease(ScopeLeaseRecord {
            lease_id: "lease-rework".into(),
            project_id: "p1".into(),
            task_id: "t-rework".into(),
            holder_run_id: "run-done".into(),
            scope: "rework-scope".into(),
            write_allowlist: vec!["src/b.rs".into()],
            acquired_at: 201,
        })
        .await
        .unwrap();

    let report2 = store.reconcile_crashed_runs_and_leases(1000).await.unwrap();
    assert_eq!(report2.released_leases, 0);
    assert_eq!(report2.reset_tasks, 0);
    assert_eq!(store.get_task("t-ready").unwrap().unwrap().status, TaskStatus::ReadyForReview);
    assert_eq!(store.get_task("t-rework").unwrap().unwrap().status, TaskStatus::Rework);
    assert!(store.get_scope_lease_by_task("t-ready").unwrap().is_some());
    assert!(store.get_scope_lease_by_task("t-rework").unwrap().is_some());
}
