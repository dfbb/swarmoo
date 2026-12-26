use swarmoo_core::{
    EventStatus, PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER,
};
use swarmoo_store::{EventNew, SwarmooStore};
use tempfile::tempdir;

#[tokio::test]
async fn event_queue_dequeues_by_priority_desc_then_created_at_asc() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let events = [
        ("worker-late", PRIORITY_WORKER, 20),
        ("admin-mid", PRIORITY_ADMIN, 15),
        ("worker-early", PRIORITY_WORKER, 10),
        ("human-second", PRIORITY_HUMAN, 30),
        ("human-first", PRIORITY_HUMAN, 25),
    ];
    for (dedup, prio, ts) in events {
        let res = store
            .enqueue_event(EventNew {
                dedup_key: dedup.into(),
                kind: "prompt".into(),
                target_bot_id: Some("bot-1".into()),
                priority: prio,
                payload_json: format!(r#"{{"k":"{dedup}"}}"#),
                created_at: ts,
            })
            .await
            .unwrap();
        assert!(res.inserted);
    }

    let mut order = Vec::new();
    while let Some(ev) = store.dequeue_next_event(100).await.unwrap() {
        assert_eq!(ev.status, EventStatus::Processing);
        order.push(ev.dedup_key);
    }

    assert_eq!(
        order,
        vec![
            "human-first",
            "human-second",
            "admin-mid",
            "worker-early",
            "worker-late",
        ]
    );
}

#[tokio::test]
async fn event_queue_enforces_dedup_idempotency_and_exponential_backoff() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let first = store
        .enqueue_event(EventNew {
            dedup_key: "wake:bot-1:1".into(),
            kind: "wake".into(),
            target_bot_id: Some("bot-1".into()),
            priority: PRIORITY_ADMIN,
            payload_json: "{}".into(),
            created_at: 100,
        })
        .await
        .unwrap();
    assert!(first.inserted);

    let dup = store
        .enqueue_event(EventNew {
            dedup_key: "wake:bot-1:1".into(),
            kind: "wake".into(),
            target_bot_id: Some("bot-1".into()),
            priority: PRIORITY_HUMAN,
            payload_json: r#"{"changed":true}"#.into(),
            created_at: 101,
        })
        .await
        .unwrap();
    assert!(!dup.inserted);
    assert_eq!(dup.event.id, first.event.id);
    assert_eq!(dup.event.priority, PRIORITY_ADMIN);

    let ev = store.dequeue_next_event(100).await.unwrap().unwrap();
    // Attempt 1 fails -> backoff = base * 2^0 = 10s (next_retry_at = 110).
    let after1 = store.fail_event(&ev.id, 100, 3, 10).await.unwrap();
    assert_eq!(after1.status, EventStatus::Pending);
    assert_eq!(after1.attempts, 1);
    assert_eq!(after1.next_retry_at, 110);
    assert!(store.dequeue_next_event(109).await.unwrap().is_none());

    // Attempt 2 fails -> backoff = base * 2^1 = 20s (next_retry_at = 130).
    let ev2 = store.dequeue_next_event(110).await.unwrap().unwrap();
    let after2 = store.fail_event(&ev2.id, 110, 3, 10).await.unwrap();
    assert_eq!(after2.status, EventStatus::Pending);
    assert_eq!(after2.attempts, 2);
    assert_eq!(after2.next_retry_at, 130);
    assert!(store.dequeue_next_event(129).await.unwrap().is_none());

    // Attempt 3 fails -> reaches max_attempts, marked Dead.
    let ev3 = store.dequeue_next_event(130).await.unwrap().unwrap();
    let after3 = store.fail_event(&ev3.id, 130, 3, 10).await.unwrap();
    assert_eq!(after3.status, EventStatus::Dead);
    assert_eq!(after3.attempts, 3);
    assert!(store.dequeue_next_event(1000).await.unwrap().is_none());
}

#[tokio::test]
async fn reopening_store_recovers_orphaned_processing_events() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("swarmoo.db");

    let event_id = {
        let store = SwarmooStore::open(&db_path).unwrap();
        let enq = store
            .enqueue_event(EventNew {
                dedup_key: "crash-test".into(),
                kind: "task".into(),
                target_bot_id: Some("bot-1".into()),
                priority: PRIORITY_HUMAN,
                payload_json: "{}".into(),
                created_at: 50,
            })
            .await
            .unwrap();
        let processing = store.dequeue_next_event(50).await.unwrap().unwrap();
        assert_eq!(processing.status, EventStatus::Processing);
        enq.event.id
    };

    // Simulate Daemon restart: reopen DB and recover orphaned processing rows.
    let reopened = SwarmooStore::open(&db_path).unwrap();
    let recovered = reopened.recover_processing_events().await.unwrap();
    assert_eq!(recovered, 1);

    let re_dequeued = reopened.dequeue_next_event(60).await.unwrap().unwrap();
    assert_eq!(re_dequeued.id, event_id);
    assert_eq!(re_dequeued.status, EventStatus::Processing);

    reopened.complete_event(&re_dequeued.id).await.unwrap();
    assert_eq!(
        reopened.get_event(&re_dequeued.id).unwrap().unwrap().status,
        EventStatus::Done
    );
}

#[tokio::test]
async fn requeue_event_restores_processing_without_incrementing_attempts_or_backoff() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let enq = store
        .enqueue_event(EventNew {
            dedup_key: "defer-waiting-human".into(),
            kind: "prompt".into(),
            target_bot_id: Some("bot-1".into()),
            priority: PRIORITY_HUMAN,
            payload_json: "{}".into(),
            created_at: 50,
        })
        .await
        .unwrap();

    let processing = store.dequeue_next_event(50).await.unwrap().unwrap();
    assert_eq!(processing.id, enq.event.id);
    assert_eq!(processing.status, EventStatus::Processing);

    let requeued = store.requeue_event(&processing.id).await.unwrap();
    assert!(requeued);

    let stored = store.get_event(&processing.id).unwrap().unwrap();
    assert_eq!(stored.status, EventStatus::Pending);
    assert_eq!(stored.attempts, 0);
    assert_eq!(stored.next_retry_at, enq.event.next_retry_at);

    // Non-processing or unknown event IDs return false and are not mutated.
    assert!(!store.requeue_event(&processing.id).await.unwrap());
    assert!(!store.requeue_event("evt-missing").await.unwrap());

    // Immediately re-dequeues at the same timestamp with zero backoff.
    let again = store.dequeue_next_event(50).await.unwrap().unwrap();
    assert_eq!(again.id, enq.event.id);
    assert_eq!(again.attempts, 0);
    assert_eq!(again.status, EventStatus::Processing);
}
