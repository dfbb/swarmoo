use std::sync::Arc;

use swarmoo_store::{
    CasResult, SwarmooStore, bot_namespace, issue_canonical_swarm_id, issue_canonical_task_id,
    issue_swarm_key, issue_task_key, project_namespace, swarm_namespace,
};
use tempfile::tempdir;

#[tokio::test]
async fn concurrent_cas_updates_allow_exactly_one_winner_and_report_conflicts() {
    let dir = tempdir().unwrap();
    let store = Arc::new(SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap());
    let ns = project_namespace("alpha");

    // Race 16 writers trying to create key at expected_version = 0.
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let store = Arc::clone(&store);
            let ns = ns.clone();
            tokio::spawn(async move {
                store
                    .cas_set_blackboard(
                        &ns,
                        "spec",
                        0,
                        &format!(r#"{{"winner":{i}}}"#),
                        &format!("bot-{i}"),
                    )
                    .await
                    .unwrap()
            })
        })
        .collect();

    let mut winners = Vec::new();
    let mut conflicts = Vec::new();
    for h in handles {
        match h.await.unwrap() {
            CasResult::Ok(entry) => winners.push(entry),
            CasResult::Conflict {
                current_version,
                current_value_json,
            } => conflicts.push((current_version, current_value_json)),
        }
    }

    assert_eq!(winners.len(), 1);
    assert_eq!(conflicts.len(), 15);
    assert_eq!(winners[0].version, 1);
    for (ver, val) in conflicts {
        assert_eq!(ver, 1);
        assert_eq!(val, winners[0].value_json);
    }

    // Race 16 writers trying to advance version 1 -> 2.
    let handles2: Vec<_> = (0..16)
        .map(|i| {
            let store = Arc::clone(&store);
            let ns = ns.clone();
            tokio::spawn(async move {
                store
                    .cas_set_blackboard(
                        &ns,
                        "spec",
                        1,
                        &format!(r#"{{"round2":{i}}}"#),
                        &format!("bot-{i}"),
                    )
                    .await
                    .unwrap()
            })
        })
        .collect();

    let mut winners2 = Vec::new();
    let mut conflicts2 = Vec::new();
    for h in handles2 {
        match h.await.unwrap() {
            CasResult::Ok(entry) => winners2.push(entry),
            CasResult::Conflict {
                current_version,
                current_value_json,
            } => conflicts2.push((current_version, current_value_json)),
        }
    }

    assert_eq!(winners2.len(), 1);
    assert_eq!(conflicts2.len(), 15);
    assert_eq!(winners2[0].version, 2);
    for (ver, val) in conflicts2 {
        assert_eq!(ver, 2);
        assert_eq!(val, winners2[0].value_json);
    }

    // Stale version update on missing key returns version 0 conflict instead of overwriting.
    let missing_conflict = store
        .cas_set_blackboard(&ns, "absent", 3, r#"{"x":1}"#, "bot-1")
        .await
        .unwrap();
    assert_eq!(
        missing_conflict,
        CasResult::Conflict {
            current_version: 0,
            current_value_json: String::new(),
        }
    );
}

#[tokio::test]
async fn blackboard_isolates_project_swarm_and_bot_namespaces_and_rejects_invalid() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let p_ns = project_namespace("p1");
    let s_ns = swarm_namespace("s1");
    let b_ns = bot_namespace("b1");

    store
        .cas_set_blackboard(&p_ns, "state", 0, r#"{"scope":"project"}"#, "admin")
        .await
        .unwrap();
    store
        .cas_set_blackboard(&s_ns, "state", 0, r#"{"scope":"swarm"}"#, "admin")
        .await
        .unwrap();
    store
        .cas_set_blackboard(&b_ns, "state", 0, r#"{"scope":"bot"}"#, "b1")
        .await
        .unwrap();

    assert_eq!(
        store.get_blackboard(&p_ns, "state").unwrap().unwrap().value_json,
        r#"{"scope":"project"}"#
    );
    assert_eq!(
        store.get_blackboard(&s_ns, "state").unwrap().unwrap().value_json,
        r#"{"scope":"swarm"}"#
    );
    assert_eq!(
        store.get_blackboard(&b_ns, "state").unwrap().unwrap().value_json,
        r#"{"scope":"bot"}"#
    );
    assert_eq!(store.list_blackboard(&p_ns, None).unwrap().len(), 1);

    let err = store
        .cas_set_blackboard("global:bad", "state", 0, "{}", "bot")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("invalid namespace"));
}

#[tokio::test]
async fn server_issued_canonical_keys_uniquely_identify_tasks_and_swarms() {
    let task_a = issue_canonical_task_id();
    let task_b = issue_canonical_task_id();
    let swarm_a = issue_canonical_swarm_id();
    let swarm_b = issue_canonical_swarm_id();

    assert!(task_a.starts_with("task-"));
    assert_ne!(task_a, task_b);
    assert!(swarm_a.starts_with("swarm-"));
    assert_ne!(swarm_a, swarm_b);

    assert_eq!(
        issue_task_key("p1", &task_a),
        ("project:p1".to_string(), format!("task/{task_a}"))
    );
    assert_eq!(
        issue_swarm_key(&swarm_a, "status"),
        (format!("swarm:{swarm_a}"), "status".to_string())
    );
}
