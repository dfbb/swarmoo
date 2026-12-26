use serde_json::json;
use swarmoo_core::{
    BotRole, EngineKind, InboxCategory, InboxItem, InboxScope, InboxStatus, MemoryTier, ModelSlot,
    PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER,
};
use swarmoo_store::{
    CostLedgerEntry, MemoryEntry, SwarmooStore, escape_fts5_query,
};
use tempfile::tempdir;

#[tokio::test]
async fn user_inbox_filters_strictly_to_four_high_signal_categories() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let all_categories = [
        ("u-decision", InboxScope::User, None, Some("p1"), InboxCategory::Decision, PRIORITY_ADMIN, 1),
        ("u-approval", InboxScope::User, None, Some("p1"), InboxCategory::Approval, PRIORITY_HUMAN, 2),
        ("u-blocker", InboxScope::User, None, Some("p2"), InboxCategory::Blocker, PRIORITY_HUMAN, 3),
        ("u-deliverable", InboxScope::User, None, Some("p2"), InboxCategory::Deliverable, PRIORITY_WORKER, 4),
        // Bot-internal categories accidentally or intentionally stored with User scope must be excluded.
        ("u-request-noise", InboxScope::User, None, Some("p1"), InboxCategory::Request, PRIORITY_WORKER, 5),
        ("u-error-noise", InboxScope::User, None, Some("p1"), InboxCategory::Error, PRIORITY_WORKER, 6),
        ("u-wake-noise", InboxScope::User, None, Some("p1"), InboxCategory::Wake, PRIORITY_WORKER, 7),
        // Bot-scoped items belong only to Bot inbox.
        ("b-req", InboxScope::Bot, Some("bot-a"), Some("p1"), InboxCategory::Request, PRIORITY_ADMIN, 8),
        ("b-wake", InboxScope::Bot, Some("bot-b"), Some("p1"), InboxCategory::Wake, PRIORITY_WORKER, 9),
    ];

    for (id, scope, target, proj, cat, prio, ts) in all_categories {
        store
            .insert_inbox_item(InboxItem {
                id: id.into(),
                scope,
                target_bot_id: target.map(Into::into),
                project_id: proj.map(Into::into),
                category: cat,
                status: InboxStatus::Pending,
                payload_json: "{}".into(),
                pow_evidence_json: None,
                priority: prio,
                created_at: ts,
            })
            .await
            .unwrap();
    }

    let global_user: Vec<_> = store
        .list_user_inbox(None, None)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(
        global_user,
        vec!["u-approval", "u-blocker", "u-decision", "u-deliverable"]
    );

    let p2_user: Vec<_> = store
        .list_user_inbox(Some("p2"), Some(InboxStatus::Pending))
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(p2_user, vec!["u-blocker", "u-deliverable"]);

    let bot_a: Vec<_> = store
        .list_bot_inbox("bot-a", None)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(bot_a, vec!["b-req"]);

    let resolved = store
        .resolve_inbox_item("u-approval", InboxStatus::Approved)
        .await
        .unwrap();
    assert_eq!(resolved.status, InboxStatus::Approved);
    let pending_after: Vec<_> = store
        .list_user_inbox(None, Some(InboxStatus::Pending))
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(
        pending_after,
        vec!["u-blocker", "u-decision", "u-deliverable"]
    );
}

#[tokio::test]
async fn cost_ledger_aggregates_by_project_bot_role_slot_usage_and_breakers() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let entries = [
        CostLedgerEntry {
            id: "c1".into(),
            project_id: "p1".into(),
            bot_id: "b1".into(),
            role: BotRole::Worker,
            engine: EngineKind::Codex,
            model_slot: ModelSlot::Coder,
            duration_ms: 1200,
            turns: 3,
            est_usage_json: json!({"input_tokens": 100, "output_tokens": 50, "estimated_cost_usd": 0.25}).to_string(),
            reason: "task_step".into(),
            created_at: 10,
        },
        CostLedgerEntry {
            id: "c2".into(),
            project_id: "p1".into(),
            bot_id: "b1".into(),
            role: BotRole::Worker,
            engine: EngineKind::Codex,
            model_slot: ModelSlot::Coder,
            duration_ms: 800,
            turns: 1,
            est_usage_json: json!({"input_tokens": 40, "output_tokens": 10, "estimated_cost_usd": 0.05}).to_string(),
            reason: "circuit_breaker:3_identical_errors".into(),
            created_at: 20,
        },
        CostLedgerEntry {
            id: "c3".into(),
            project_id: "p2".into(),
            bot_id: "b2".into(),
            role: BotRole::Reviewer,
            engine: EngineKind::ClaudeCode,
            model_slot: ModelSlot::Reviewer,
            duration_ms: 500,
            turns: 2,
            est_usage_json: json!({"input_tokens": 200, "output_tokens": 100, "estimated_cost_usd": 0.50}).to_string(),
            reason: "cross_review".into(),
            created_at: 30,
        },
    ];

    for entry in entries {
        store.record_cost(entry).await.unwrap();
    }

    let report = store.ledger_report(None).unwrap();
    assert_eq!(report.summary.total_turns, 6);
    assert_eq!(report.summary.total_duration_ms, 2500);
    assert_eq!(report.summary.breaker_trips, 1);
    assert_eq!(report.est_usage.input_tokens, 340);
    assert_eq!(report.est_usage.output_tokens, 160);
    assert!((report.est_usage.estimated_cost_usd - 0.80).abs() < 1e-9);

    assert_eq!(report.summary.by_project.len(), 2);
    assert_eq!(report.summary.by_bot.len(), 2);
    assert_eq!(report.summary.by_slot.len(), 2);
    assert_eq!(report.by_role.len(), 2);

    let p1 = report
        .summary
        .by_project
        .iter()
        .find(|b| b.key == "p1")
        .unwrap();
    assert_eq!(p1.turns, 4);
    assert_eq!(p1.duration_ms, 2000);
    assert_eq!(p1.breaker_trips, 1);

    let reviewer_role = report.by_role.iter().find(|b| b.key == "reviewer").unwrap();
    assert_eq!(reviewer_role.turns, 2);
    assert_eq!(reviewer_role.duration_ms, 500);
    assert_eq!(reviewer_role.breaker_trips, 0);

    let p1_only = store.ledger_summary(Some("p1")).unwrap();
    assert_eq!(p1_only.total_turns, 4);
    assert_eq!(p1_only.total_duration_ms, 2000);
    assert_eq!(p1_only.breaker_trips, 1);
}

#[tokio::test]
async fn fts5_search_escapes_special_operators_and_respects_project_and_tier() {
    assert_eq!(escape_fts5_query(""), "");
    assert_eq!(escape_fts5_query("*** ---"), "");
    assert_eq!(
        escape_fts5_query(r#"foo:bar -baz * OR AND NOT "unclosed"#),
        r#""foo:bar" "-baz" "OR" "AND" "NOT" """unclosed""#
    );

    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    store
        .upsert_memory_entry(MemoryEntry {
            id: "mem-1".into(),
            project_id: "p1".into(),
            tier: MemoryTier::Warm,
            ref_key: "adr/001-cas".into(),
            content: "project:alpha-1 uses CAS optimistic locking".into(),
            created_at: 1,
        })
        .await
        .unwrap();
    store
        .upsert_memory_entry(MemoryEntry {
            id: "mem-2".into(),
            project_id: "p1".into(),
            tier: MemoryTier::Cold,
            ref_key: "transcript/worker-1".into(),
            content: "project:alpha-1 worker transcript".into(),
            created_at: 2,
        })
        .await
        .unwrap();
    store
        .upsert_memory_entry(MemoryEntry {
            id: "mem-3".into(),
            project_id: "p2".into(),
            tier: MemoryTier::Warm,
            ref_key: "adr/other".into(),
            content: "project:alpha-1 in another project".into(),
            created_at: 3,
        })
        .await
        .unwrap();

    // Queries packed with FTS5 operators/punctuation must never error.
    for tricky in [
        "project:alpha-1",
        "CAS*",
        "OR AND NOT NEAR",
        r#""unclosed quote"#,
        "--- *** :::",
        "alpha -beta",
    ] {
        let _ = store
            .search_memory_fts("p1", tricky, None, 10)
            .expect("fts5 query must not error");
    }

    let warm_hits = store
        .search_memory_fts("p1", "project:alpha-1", Some(MemoryTier::Warm), 10)
        .unwrap();
    assert_eq!(warm_hits.len(), 1);
    assert_eq!(warm_hits[0].id, "mem-1");
    assert_eq!(warm_hits[0].tier, MemoryTier::Warm);
    assert_eq!(warm_hits[0].ref_key, "adr/001-cas");

    store.delete_memory_entry("mem-1").await.unwrap();
    let after_delete = store
        .search_memory_fts("p1", "CAS*", Some(MemoryTier::Warm), 10)
        .unwrap();
    assert!(after_delete.is_empty());
}
