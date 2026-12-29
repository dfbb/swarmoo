use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use swarmoo_core::{
    BlackboardEntry, Bot, BotState, ChatMessage, EventStatus, InboxItem, Project,
    ScheduledEvent,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::blackboard::CasResult;
use crate::codec::{enum_to_str, opt_enum_to_str, str_to_enum};
use crate::error::{Result, StoreError};
use crate::queue::{EnqueueResult, EventNew};
use crate::records::{CostLedgerEntry, MemoryEntry};

const DEFAULT_CHANNEL_CAP: usize = 4096;
const DEFAULT_MAX_BATCH: usize = 64;

type CommitNotify = Box<dyn FnOnce(std::result::Result<(), String>) + Send>;
type TxJob =
    Box<dyn FnOnce(std::result::Result<&Transaction<'_>, String>) -> CommitNotify + Send>;

/// Dedicated OS thread writer actor that coalesces concurrent mutations into a single
/// SQLite `BEGIN IMMEDIATE` WAL transaction without blocking Tokio workers.
#[derive(Clone)]
pub(crate) struct GroupCommitWriter {
    tx: mpsc::Sender<TxJob>,
}

impl GroupCommitWriter {
    pub(crate) fn spawn(writer: Arc<Mutex<Connection>>) -> Self {
        let (tx, mut rx) = mpsc::channel::<TxJob>(DEFAULT_CHANNEL_CAP);
        std::thread::Builder::new()
            .name("swarmoo-sqlite-writer".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(DEFAULT_MAX_BATCH);
                while let Some(first) = rx.blocking_recv() {
                    batch.push(first);
                    while batch.len() < DEFAULT_MAX_BATCH {
                        match rx.try_recv() {
                            Ok(item) => batch.push(item),
                            Err(_) => break,
                        }
                    }
                    execute_batch(&writer, std::mem::take(&mut batch));
                }
            })
            .expect("failed to spawn swarmoo-sqlite-writer thread");

        Self { tx }
    }

    pub(crate) async fn write<T, F>(&self, op: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel::<Result<T>>();
        let job = make_tx_job(reply_tx, op);
        self.tx
            .send(job)
            .await
            .map_err(|_| StoreError::WriterClosed)?;
        reply_rx.await.map_err(|_| StoreError::WriterClosed)?
    }
}

fn make_tx_job<T, F>(reply_tx: oneshot::Sender<Result<T>>, op: F) -> TxJob
where
    T: Send + 'static,
    F: FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
{
    Box::new(move |tx_res| match tx_res {
        Ok(tx) => {
            let outcome = match tx.execute_batch("SAVEPOINT swarmoo_op;") {
                Ok(()) => match op(tx) {
                    Ok(val) => match tx.execute_batch("RELEASE SAVEPOINT swarmoo_op;") {
                        Ok(()) => Ok(val),
                        Err(e) => {
                            let _ = tx.execute_batch(
                                "ROLLBACK TO SAVEPOINT swarmoo_op; RELEASE SAVEPOINT swarmoo_op;",
                            );
                            Err(StoreError::Sqlite(e))
                        }
                    },
                    Err(err) => {
                        let _ = tx.execute_batch(
                            "ROLLBACK TO SAVEPOINT swarmoo_op; RELEASE SAVEPOINT swarmoo_op;",
                        );
                        Err(err)
                    }
                },
                Err(e) => Err(StoreError::Sqlite(e)),
            };
            Box::new(move |commit_res: std::result::Result<(), String>| {
                let final_res = match commit_res {
                    Ok(()) => outcome,
                    Err(msg) => Err(StoreError::Io(std::io::Error::other(msg))),
                };
                let _ = reply_tx.send(final_res);
            })
        }
        Err(msg) => {
            let _ = reply_tx.send(Err(StoreError::Io(std::io::Error::other(msg))));
            Box::new(|_| {})
        }
    })
}

fn execute_batch(writer: &Mutex<Connection>, batch: Vec<TxJob>) {
    let mut conn = writer.lock();
    let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => {
            let msg = e.to_string();
            for job in batch {
                let notify = job(Err(msg.clone()));
                notify(Ok(()));
            }
            return;
        }
    };

    let mut notifiers = Vec::with_capacity(batch.len());
    for job in batch {
        notifiers.push(job(Ok(&tx)));
    }

    match tx.commit() {
        Ok(()) => {
            for notify in notifiers {
                notify(Ok(()));
            }
        }
        Err(e) => {
            let msg = e.to_string();
            for notify in notifiers {
                notify(Err(msg.clone()));
            }
        }
    }
}

pub(crate) fn row_to_event(r: &Row<'_>) -> rusqlite::Result<Result<ScheduledEvent>> {
    let id: String = r.get(0)?;
    let dedup_key: String = r.get(1)?;
    let kind: String = r.get(2)?;
    let target_bot_id: Option<String> = r.get(3)?;
    let priority: i32 = r.get(4)?;
    let payload_json: String = r.get(5)?;
    let attempts: i64 = r.get(6)?;
    let next_retry_at: i64 = r.get(7)?;
    let status: String = r.get(8)?;
    let created_at: i64 = r.get(9)?;
    Ok((|| {
        Ok(ScheduledEvent {
            id,
            dedup_key,
            kind,
            target_bot_id,
            priority,
            payload_json,
            attempts: attempts.max(0) as u32,
            next_retry_at,
            status: str_to_enum(&status)?,
            created_at,
        })
    })())
}

pub(crate) fn enqueue_event(tx: &Transaction<'_>, new: &EventNew) -> Result<EnqueueResult> {
    let id = format!("evt-{}", Uuid::new_v4().simple());
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO event_queue (
            id, dedup_key, kind, target_bot_id, priority,
            payload_json, attempts, next_retry_at, status, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, 'pending', ?7)",
        params![
            id,
            new.dedup_key,
            new.kind,
            new.target_bot_id,
            new.priority,
            new.payload_json,
            new.created_at,
        ],
    )?;
    if inserted == 1 {
        return Ok(EnqueueResult {
            event: ScheduledEvent {
                id,
                dedup_key: new.dedup_key.clone(),
                kind: new.kind.clone(),
                target_bot_id: new.target_bot_id.clone(),
                priority: new.priority,
                payload_json: new.payload_json.clone(),
                attempts: 0,
                next_retry_at: new.created_at,
                status: EventStatus::Pending,
                created_at: new.created_at,
            },
            inserted: true,
        });
    }
    let existing = tx
        .query_row(
            "SELECT id, dedup_key, kind, target_bot_id, priority,
                    payload_json, attempts, next_retry_at, status, created_at
             FROM event_queue WHERE dedup_key = ?1",
            params![new.dedup_key],
            row_to_event,
        )??;
    Ok(EnqueueResult {
        event: existing,
        inserted: false,
    })
}

pub(crate) fn dequeue_next_event(tx: &Transaction<'_>, now: i64) -> Result<Option<ScheduledEvent>> {
    let next = tx
        .query_row(
            "SELECT id, dedup_key, kind, target_bot_id, priority,
                    payload_json, attempts, next_retry_at, status, created_at
             FROM event_queue
             WHERE status = 'pending' AND next_retry_at <= ?1
             ORDER BY priority DESC, created_at ASC, id ASC
             LIMIT 1",
            params![now],
            row_to_event,
        )
        .optional()
        .map_err(StoreError::from)
        .and_then(|opt| opt.transpose())?;

    let Some(mut ev) = next else {
        return Ok(None);
    };
    tx.execute(
        "UPDATE event_queue SET status = 'processing' WHERE id = ?1",
        params![ev.id],
    )?;
    ev.status = EventStatus::Processing;
    Ok(Some(ev))
}

pub(crate) fn claim_event(tx: &Transaction<'_>, id: &str) -> Result<usize> {
    let changed = tx.execute(
        "UPDATE event_queue SET status = 'processing' WHERE id = ?1 AND status = 'pending'",
        params![id],
    )?;
    Ok(changed)
}

pub(crate) fn complete_event(tx: &Transaction<'_>, id: &str) -> Result<()> {
    let changed = tx.execute(
        "UPDATE event_queue SET status = 'done' WHERE id = ?1",
        params![id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("event:{id}")));
    }
    Ok(())
}

pub(crate) fn requeue_event(tx: &Transaction<'_>, id: &str) -> Result<usize> {
    let changed = tx.execute(
        "UPDATE event_queue SET status = 'pending' WHERE id = ?1 AND status = 'processing'",
        params![id],
    )?;
    Ok(changed)
}

pub(crate) fn fail_event(
    tx: &Transaction<'_>,
    id: &str,
    now: i64,
    max_attempts: u32,
    base_backoff_secs: i64,
) -> Result<ScheduledEvent> {
    let mut ev = tx
        .query_row(
            "SELECT id, dedup_key, kind, target_bot_id, priority,
                    payload_json, attempts, next_retry_at, status, created_at
             FROM event_queue WHERE id = ?1",
            params![id],
            row_to_event,
        )
        .optional()?
        .transpose()?
        .ok_or_else(|| StoreError::NotFound(format!("event:{id}")))?;

    ev.attempts = ev.attempts.saturating_add(1);
    if ev.attempts >= max_attempts {
        ev.status = EventStatus::Dead;
        ev.next_retry_at = now;
    } else {
        let shift = (ev.attempts - 1).min(20);
        let delay = base_backoff_secs.max(1).saturating_mul(1_i64 << shift);
        ev.status = EventStatus::Pending;
        ev.next_retry_at = now.saturating_add(delay);
    }

    tx.execute(
        "UPDATE event_queue
         SET attempts = ?1, status = ?2, next_retry_at = ?3
         WHERE id = ?4",
        params![
            i64::from(ev.attempts),
            enum_to_str(&ev.status)?,
            ev.next_retry_at,
            ev.id
        ],
    )?;
    Ok(ev)
}

pub(crate) fn recover_processing_events(tx: &Transaction<'_>) -> Result<usize> {
    let count = tx.execute(
        "UPDATE event_queue SET status = 'pending' WHERE status = 'processing'",
        [],
    )?;
    Ok(count)
}

pub(crate) fn cas_set_blackboard(
    tx: &Transaction<'_>,
    namespace: &str,
    key: &str,
    expected_version: u64,
    value_json: &str,
    updated_by: &str,
) -> Result<CasResult> {
    let now = Utc::now().timestamp();
    if expected_version == 0 {
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO blackboard_entries (
                namespace, key, version, value_json, updated_by, updated_at
            ) VALUES (?1, ?2, 1, ?3, ?4, ?5)",
            params![namespace, key, value_json, updated_by, now],
        )?;
        if inserted == 1 {
            return Ok(CasResult::Ok(BlackboardEntry {
                namespace: namespace.to_owned(),
                key: key.to_owned(),
                version: 1,
                value_json: value_json.to_owned(),
                updated_by: updated_by.to_owned(),
                updated_at: now,
            }));
        }
    } else {
        let updated = tx.execute(
            "UPDATE blackboard_entries
             SET value_json = ?1, version = version + 1, updated_by = ?2, updated_at = ?3
             WHERE namespace = ?4 AND key = ?5 AND version = ?6",
            params![value_json, updated_by, now, namespace, key, expected_version as i64],
        )?;
        if updated == 1 {
            let new_version = expected_version + 1;
            return Ok(CasResult::Ok(BlackboardEntry {
                namespace: namespace.to_owned(),
                key: key.to_owned(),
                version: new_version,
                value_json: value_json.to_owned(),
                updated_by: updated_by.to_owned(),
                updated_at: now,
            }));
        }
    }

    let current = tx
        .query_row(
            "SELECT version, value_json FROM blackboard_entries WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    match current {
        Some((ver, val)) => Ok(CasResult::Conflict {
            current_version: ver.max(0) as u64,
            current_value_json: val,
        }),
        None => Ok(CasResult::Conflict {
            current_version: 0,
            current_value_json: String::new(),
        }),
    }
}

pub(crate) fn upsert_project(tx: &Transaction<'_>, p: &Project) -> Result<()> {
    let readonly_repos: Vec<String> = p
        .readonly_repos
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    tx.execute(
        "INSERT INTO projects (
            id, name, primary_repo_path, readonly_repos_json,
            safety_mode, jrpg_theme, template_source, config_json
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
        ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            primary_repo_path = excluded.primary_repo_path,
            readonly_repos_json = excluded.readonly_repos_json,
            safety_mode = excluded.safety_mode,
            jrpg_theme = excluded.jrpg_theme,
            template_source = excluded.template_source,
            config_json = excluded.config_json",
        params![
            p.id,
            p.name,
            p.primary_repo_path.to_string_lossy().as_ref(),
            serde_json::to_string(&readonly_repos)?,
            enum_to_str(&p.safety_mode)?,
            enum_to_str(&p.jrpg_theme)?,
            p.template_source,
            serde_json::to_string(&p.config_json)?,
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_bot(tx: &Transaction<'_>, b: &Bot) -> Result<()> {
    tx.execute(
        "INSERT INTO bots (
            id, project_id, nickname, avatar_id, engine, role, model_slot,
            safety_mode, account_profile, mcp_enabled, state, worktree_path, bare_profile
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
        ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            nickname = excluded.nickname,
            avatar_id = excluded.avatar_id,
            engine = excluded.engine,
            role = excluded.role,
            model_slot = excluded.model_slot,
            safety_mode = excluded.safety_mode,
            account_profile = excluded.account_profile,
            mcp_enabled = excluded.mcp_enabled,
            state = excluded.state,
            worktree_path = excluded.worktree_path,
            bare_profile = excluded.bare_profile",
        params![
            b.id,
            b.project_id,
            b.nickname,
            b.avatar_id,
            enum_to_str(&b.engine)?,
            enum_to_str(&b.role)?,
            enum_to_str(&b.model_slot)?,
            opt_enum_to_str(&b.safety_mode)?,
            b.account_profile,
            i64::from(b.mcp_enabled),
            enum_to_str(&b.state)?,
            b.worktree_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            i64::from(b.bare_profile),
        ],
    )?;
    Ok(())
}

pub(crate) fn delete_project(tx: &Transaction<'_>, id: &str) -> Result<usize> {
    tx.execute("DELETE FROM bots WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM chat_messages WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM inbox_items WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM blackboard_tasks WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM worker_runs WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM scope_leases WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM capability_bindings WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM memory_entries WHERE project_id = ?1", params![id])?;
    tx.execute("DELETE FROM cost_ledger WHERE project_id = ?1", params![id])?;
    let changed = tx.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
    Ok(changed)
}

pub(crate) fn delete_bot(tx: &Transaction<'_>, bot_id: &str) -> Result<usize> {
    tx.execute(
        "DELETE FROM event_queue WHERE target_bot_id = ?1 AND status IN ('pending', 'processing')",
        params![bot_id],
    )?;
    let changed = tx.execute("DELETE FROM bots WHERE id = ?1", params![bot_id])?;
    Ok(changed)
}

pub(crate) fn update_bot_state(tx: &Transaction<'_>, bot_id: &str, state: BotState) -> Result<()> {
    let changed = tx.execute(
        "UPDATE bots SET state = ?1 WHERE id = ?2",
        params![enum_to_str(&state)?, bot_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("bot:{bot_id}")));
    }
    Ok(())
}

pub(crate) fn append_chat_message(tx: &Transaction<'_>, m: &ChatMessage) -> Result<()> {
    tx.execute(
        "INSERT INTO chat_messages (
            id, project_id, channel_id, sender_bot_id, priority, content, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            m.id,
            m.project_id,
            m.channel_id,
            m.sender_bot_id,
            m.priority,
            m.content,
            m.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn insert_inbox_item(tx: &Transaction<'_>, item: &InboxItem) -> Result<()> {
    tx.execute(
        "INSERT INTO inbox_items (
            id, scope, target_bot_id, project_id, category, status,
            payload_json, pow_evidence_json, priority, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            item.id,
            enum_to_str(&item.scope)?,
            item.target_bot_id,
            item.project_id,
            enum_to_str(&item.category)?,
            enum_to_str(&item.status)?,
            item.payload_json,
            item.pow_evidence_json,
            item.priority,
            item.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn row_to_inbox_item(r: &Row<'_>) -> rusqlite::Result<Result<InboxItem>> {
    let id: String = r.get(0)?;
    let scope: String = r.get(1)?;
    let target_bot_id: Option<String> = r.get(2)?;
    let project_id: Option<String> = r.get(3)?;
    let category: String = r.get(4)?;
    let status: String = r.get(5)?;
    let payload_json: String = r.get(6)?;
    let pow_evidence_json: Option<String> = r.get(7)?;
    let priority: i32 = r.get(8)?;
    let created_at: i64 = r.get(9)?;
    Ok((|| {
        Ok(InboxItem {
            id,
            scope: str_to_enum(&scope)?,
            target_bot_id,
            project_id,
            category: str_to_enum(&category)?,
            status: str_to_enum(&status)?,
            payload_json,
            pow_evidence_json,
            priority,
            created_at,
        })
    })())
}

pub(crate) fn resolve_inbox_item_with_note(
    tx: &Transaction<'_>,
    id: &str,
    status: swarmoo_core::InboxStatus,
    note: Option<&str>,
) -> Result<InboxItem> {
    let clean_note = note.map(str::trim).filter(|s| !s.is_empty());
    if let Some(note_text) = clean_note {
        let existing_payload: String = tx
            .query_row(
                "SELECT payload_json FROM inbox_items WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => StoreError::NotFound(format!("inbox:{id}")),
                other => StoreError::Sqlite(other),
            })?;
        let merged_payload = match serde_json::from_str::<serde_json::Value>(&existing_payload) {
            Ok(serde_json::Value::Object(mut obj)) => {
                obj.insert(
                    "resolution_note".into(),
                    serde_json::Value::String(note_text.to_string()),
                );
                serde_json::Value::Object(obj).to_string()
            }
            _ => serde_json::json!({
                "raw": existing_payload,
                "resolution_note": note_text,
            })
            .to_string(),
        };
        tx.execute(
            "UPDATE inbox_items SET status = ?1, payload_json = ?2 WHERE id = ?3",
            params![enum_to_str(&status)?, merged_payload, id],
        )?;
    } else {
        let changed = tx.execute(
            "UPDATE inbox_items SET status = ?1 WHERE id = ?2",
            params![enum_to_str(&status)?, id],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound(format!("inbox:{id}")));
        }
    }
    tx.query_row(
        "SELECT id, scope, target_bot_id, project_id, category, status,
                payload_json, pow_evidence_json, priority, created_at
         FROM inbox_items WHERE id = ?1",
        params![id],
        row_to_inbox_item,
    )?
}

pub(crate) fn record_cost(tx: &Transaction<'_>, entry: &CostLedgerEntry) -> Result<()> {
    tx.execute(
        "INSERT INTO cost_ledger (
            id, project_id, bot_id, role, engine, model_slot,
            duration_ms, turns, est_usage_json, reason, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            entry.id,
            entry.project_id,
            entry.bot_id,
            enum_to_str(&entry.role)?,
            enum_to_str(&entry.engine)?,
            enum_to_str(&entry.model_slot)?,
            entry.duration_ms as i64,
            entry.turns as i64,
            entry.est_usage_json,
            entry.reason,
            entry.created_at,
        ],
    )?;
    Ok(())
}

pub(crate) fn upsert_memory_entry(tx: &Transaction<'_>, entry: &MemoryEntry) -> Result<()> {
    let tier = enum_to_str(&entry.tier)?;
    tx.execute(
        "INSERT INTO memory_entries (id, project_id, tier, ref_key, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            tier = excluded.tier,
            ref_key = excluded.ref_key,
            content = excluded.content,
            created_at = excluded.created_at",
        params![
            entry.id,
            entry.project_id,
            tier,
            entry.ref_key,
            entry.content,
            entry.created_at,
        ],
    )?;
    tx.execute("DELETE FROM memory_fts WHERE entry_id = ?1", params![entry.id])?;
    tx.execute(
        "INSERT INTO memory_fts (entry_id, project_id, tier, ref_key, content)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![entry.id, entry.project_id, tier, entry.ref_key, entry.content],
    )?;
    Ok(())
}

pub(crate) fn delete_memory_entry(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute("DELETE FROM memory_entries WHERE id = ?1", params![id])?;
    tx.execute("DELETE FROM memory_fts WHERE entry_id = ?1", params![id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_begin_error_returns_typed_err_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("readonly.db");
        let setup = Connection::open(&db).unwrap();
        setup.execute_batch("CREATE TABLE t(x INT);").unwrap();
        drop(setup);

        let ro = Connection::open_with_flags(
            &db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let writer = GroupCommitWriter::spawn(Arc::new(Mutex::new(ro)));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let res: Result<usize> = rt.block_on(writer.write(|tx| {
            tx.execute("INSERT INTO t VALUES (1)", [])?;
            Ok(1usize)
        }));
        assert!(res.is_err(), "read-only begin/write must return Err, not panic");
    }

    #[test]
    fn failing_job_rolls_back_only_its_savepoint_and_preserves_batch_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("savepoint.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE items(k TEXT PRIMARY KEY, v INT);")
            .unwrap();
        let writer = Arc::new(Mutex::new(conn));

        let (tx1, rx1) = oneshot::channel();
        let (tx2, rx2) = oneshot::channel();
        let (tx3, rx3) = oneshot::channel();
        let (tx4, rx4) = oneshot::channel();

        let job1 = make_tx_job(tx1, |tx| {
            tx.execute("INSERT INTO items VALUES ('ok1', 1)", [])?;
            Ok(1usize)
        });
        let job2 = make_tx_job(tx2, |tx| {
            tx.execute("INSERT INTO items VALUES ('partial_err', 2)", [])?;
            Err::<usize, _>(StoreError::NotFound("simulated".into()))
        });
        let job3 = make_tx_job(tx3, |tx| {
            tx.execute("INSERT INTO items VALUES ('partial_constraint', 3)", [])?;
            // Force a SQLite constraint error inside the same compound job.
            tx.execute("INSERT INTO items VALUES ('ok1', 999)", [])?;
            Ok(3usize)
        });
        let job4 = make_tx_job(tx4, |tx| {
            tx.execute("INSERT INTO items VALUES ('ok2', 4)", [])?;
            Ok(4usize)
        });

        execute_batch(&writer, vec![job1, job2, job3, job4]);

        assert_eq!(rx1.blocking_recv().unwrap().unwrap(), 1);
        assert!(rx2.blocking_recv().unwrap().is_err());
        assert!(rx3.blocking_recv().unwrap().is_err());
        assert_eq!(rx4.blocking_recv().unwrap().unwrap(), 4);

        let verify = Connection::open(&db).unwrap();
        let mut stmt = verify
            .prepare("SELECT k, v FROM items ORDER BY k ASC")
            .unwrap();
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, vec![("ok1".into(), 1), ("ok2".into(), 4)]);
    }
}
