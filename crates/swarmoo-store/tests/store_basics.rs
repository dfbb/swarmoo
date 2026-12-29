use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::json;
use swarmoo_core::{
    BlackboardTask, Bot, BotRole, BotState, ChatMessage, EngineKind, InboxCategory, InboxItem,
    InboxScope, InboxStatus, JrpgTheme, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN,
    PRIORITY_WORKER, PowCommandResult, PowEvidence, Project, RiskLane, SafetyMode,
    TaskExecutionMode, TaskStatus,
};
use swarmoo_store::{SCHEMA_VERSION, SwarmooStore};
use tempfile::tempdir;

#[tokio::test]
async fn opening_db_creates_all_nine_locked_tables_with_wal_and_key_columns() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("swarmoo.db");
    let _store = SwarmooStore::open(&db_path).expect("open store");

    let conn = Connection::open(&db_path).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");

    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    for required in [
        "projects",
        "bots",
        "chat_messages",
        "inbox_items",
        "blackboard_entries",
        "blackboard_tasks",
        "event_queue",
        "memory_entries",
        "memory_fts",
        "cost_ledger",
        "worker_runs",
        "scope_leases",
        "capability_bindings",
        "skill_script_trust",
        "skill_telemetry",
    ] {
        assert!(
            tables.iter().any(|t| t == required),
            "missing table {required}, found: {tables:?}"
        );
    }
    assert!(
        !tables.iter().any(|t| t == "capability_fts"),
        "capability_fts must not exist in v2 schema"
    );
    let user_version: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, SCHEMA_VERSION);
    assert_eq!(user_version, 3);

    let columns = |table: &str| -> Vec<(String, i64)> {
        let mut s = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        s.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };

    let proj_cols = columns("projects");
    assert!(proj_cols.iter().any(|(n, _)| n == "config_json"));

    let bot_cols = columns("bots");
    assert!(bot_cols.iter().any(|(n, notnull)| n == "safety_mode" && *notnull == 0));
    assert!(bot_cols.iter().any(|(n, notnull)| n == "account_profile" && *notnull == 0));
    assert!(bot_cols.iter().any(|(n, _)| n == "mcp_enabled"));

    let task_cols = columns("blackboard_tasks");
    assert!(!task_cols.iter().any(|(n, _)| n == "reviewer_bot_id"));
    assert!(task_cols.iter().any(|(n, _)| n == "pow_evidence_json"));
    assert!(task_cols.iter().any(|(n, _)| n == "lane"));
    assert!(task_cols.iter().any(|(n, _)| n == "execution_mode"));
    assert!(task_cols.iter().any(|(n, _)| n == "scope"));
    assert!(task_cols.iter().any(|(n, _)| n == "ratchet_attempts"));
    assert!(task_cols.iter().any(|(n, _)| n == "review_reports_json"));
}

#[tokio::test]
async fn crud_round_trips_all_core_entities() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let project = Project {
        id: "proj-1".into(),
        name: "Swarmoo".into(),
        primary_repo_path: PathBuf::from("/repos/swarmoo"),
        readonly_repos: vec![PathBuf::from("/repos/ref")],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::HeroesDemonLord,
        template_source: Some("starter".into()),
        config_json: json!({"sleepytoken": {"enabled": false}}),
    };
    store.upsert_project(project.clone()).await.unwrap();
    assert_eq!(store.get_project("proj-1").unwrap(), Some(project));
    assert_eq!(store.list_projects().unwrap().len(), 1);

    let bot = Bot {
        id: "bot-1".into(),
        project_id: "proj-1".into(),
        nickname: "Alice".into(),
        avatar_id: "hero-1".into(),
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        model_slot: ModelSlot::Coder,
        safety_mode: None,
        account_profile: Some("work".into()),
        mcp_enabled: true,
        state: BotState::Coding,
        worktree_path: Some(PathBuf::from("/wt/task-1")),
        bare_profile: true,
    };
    store.upsert_bot(bot.clone()).await.unwrap();
    assert_eq!(store.get_bot("bot-1").unwrap(), Some(bot));
    assert_eq!(store.list_bots(Some("proj-1")).unwrap().len(), 1);

    store
        .update_bot_state("bot-1", BotState::Reviewing)
        .await
        .unwrap();
    assert_eq!(
        store.get_bot("bot-1").unwrap().unwrap().state,
        BotState::Reviewing
    );

    let main_msg = ChatMessage {
        id: "m1".into(),
        project_id: "proj-1".into(),
        channel_id: "main".into(),
        sender_bot_id: "human".into(),
        priority: PRIORITY_HUMAN,
        content: "ship it".into(),
        created_at: 100,
    };
    let swarm_msg = ChatMessage {
        id: "m2".into(),
        project_id: "proj-1".into(),
        channel_id: "swarm:task-1".into(),
        sender_bot_id: "bot-1".into(),
        priority: PRIORITY_WORKER,
        content: "working on slice 1".into(),
        created_at: 101,
    };
    store.append_chat_message(main_msg.clone()).await.unwrap();
    store.append_chat_message(swarm_msg.clone()).await.unwrap();
    assert_eq!(
        store.list_chat_messages("proj-1", "main", 10).unwrap(),
        vec![main_msg]
    );
    assert_eq!(
        store
            .list_chat_messages("proj-1", "swarm:task-1", 10)
            .unwrap(),
        vec![swarm_msg]
    );

    let inbox = InboxItem {
        id: "ib-1".into(),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some("proj-1".into()),
        category: InboxCategory::Approval,
        status: InboxStatus::Pending,
        payload_json: json!({"cmd": "git push"}).to_string(),
        pow_evidence_json: None,
        priority: PRIORITY_ADMIN,
        created_at: 200,
    };
    store.insert_inbox_item(inbox.clone()).await.unwrap();
    assert_eq!(store.get_inbox_item("ib-1").unwrap(), Some(inbox));

    let pow = PowEvidence {
        commands: vec![PowCommandResult {
            command: "cargo test".into(),
            exit_code: 0,
            summary: "14 passed".into(),
        }],
        diff_stat: "1 file changed".into(),
        notes: None,
        ratchets: vec![],
    };
    let task = BlackboardTask {
        id: "task-1".into(),
        project_id: "proj-1".into(),
        swarm_id: Some("swarm-1".into()),
        title: "Implement store".into(),
        description: "v2 task".into(),
        deps: vec!["task-0".into()],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "store".into(),
        write_allowlist: vec!["crates/swarmoo-store/**".into()],
        scenarios: vec!["feature-standard".into()],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: Some("bot-1".into()),
        branch: Some("feat/store".into()),
        status: TaskStatus::ReadyForReview,
        pow_status: Some("passed".into()),
        pow_evidence_json: Some(serde_json::to_string(&pow).unwrap()),
        review_rounds: 1,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    };
    store.upsert_task(task.clone()).await.unwrap();
    assert_eq!(store.get_task("task-1").unwrap(), Some(task));
    assert_eq!(store.list_tasks(Some("proj-1")).unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_group_commit_writes_and_wal_reads_proceed_without_sqlite_busy() {
    let dir = tempdir().unwrap();
    let store = Arc::new(SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap());

    let writer_tasks = (0..64).map(|i| {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            let msg = ChatMessage {
                id: format!("burst-{i}"),
                project_id: "proj-burst".into(),
                channel_id: "main".into(),
                sender_bot_id: "worker".into(),
                priority: PRIORITY_WORKER,
                content: format!("payload-{i}"),
                created_at: i as i64,
            };
            store.append_chat_message(msg).await.unwrap();
        })
    });

    let reader_tasks = (0..16).map(|_| {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            for _ in 0..20 {
                let _ = store.list_chat_messages("proj-burst", "main", 100).unwrap();
                tokio::task::yield_now().await;
            }
        })
    });

    for t in writer_tasks {
        t.await.unwrap();
    }
    for t in reader_tasks {
        t.await.unwrap();
    }

    let persisted = store.list_chat_messages("proj-burst", "main", 100).unwrap();
    assert_eq!(persisted.len(), 64);

    // Requesting fewer rows than stored must return the newest `limit` in chronological order.
    let latest_five = store.list_chat_messages("proj-burst", "main", 5).unwrap();
    let contents: Vec<&str> = latest_five.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(
        contents,
        vec!["payload-59", "payload-60", "payload-61", "payload-62", "payload-63"]
    );
}
