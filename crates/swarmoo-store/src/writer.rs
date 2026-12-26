use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use swarmoo_core::{
    BlackboardEntry, BlackboardTask, Bot, BotState, ChatMessage, EventStatus, InboxItem, Project,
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

pub(crate) enum WriteOp {
    UpsertProject(Project),
    UpsertBot(Bot),
    UpdateBotState {
        bot_id: String,
        state: BotState,
    },
    AppendChatMessage(ChatMessage),
    InsertInboxItem(InboxItem),
    ResolveInboxItem {
        id: String,
        status: swarmoo_core::InboxStatus,
    },
    UpsertTask(BlackboardTask),
    RecordCost(CostLedgerEntry),
    UpsertMemoryEntry(MemoryEntry),
    DeleteMemoryEntry {
        id: String,
    },
    CasSetBlackboard {
        namespace: String,
        key: String,
        expected_version: u64,
        value_json: String,
        updated_by: String,
    },
    EnqueueEvent(EventNew),
    DequeueNextEvent {
        now: i64,
    },
    CompleteEvent {
        id: String,
    },
    RequeueEvent {
        id: String,
    },
    FailEvent {
        id: String,
        now: i64,
        max_attempts: u32,
        base_backoff_secs: i64,
    },
    RecoverProcessingEvents,
    Flush,
}

pub(crate) enum OpOutcome {
    Unit(Result<()>),
    Cas(Result<CasResult>),
    Enqueue(Result<EnqueueResult>),
    OptEvent(Result<Option<ScheduledEvent>>),
    Event(Result<ScheduledEvent>),
    Inbox(Result<InboxItem>),
    Count(Result<usize>),
}

struct Envelope {
    op: WriteOp,
    reply: oneshot::Sender<OpOutcome>,
}

/// Dedicated OS thread writer actor that coalesces concurrent mutations into a single
/// SQLite `BEGIN IMMEDIATE` WAL transaction without blocking Tokio workers.
#[derive(Clone)]
pub(crate) struct GroupCommitWriter {
    tx: mpsc::Sender<Envelope>,
}

impl GroupCommitWriter {
    pub(crate) fn spawn(writer: Arc<Mutex<Connection>>) -> Self {
        let (tx, mut rx) = mpsc::channel::<Envelope>(DEFAULT_CHANNEL_CAP);
        std::thread::Builder::new()
            .name("swarmoo-sqlite-writer".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(DEFAULT_MAX_BATCH);
                while let Some(first) = rx.blocking_recv() {
                    batch.clear();
                    batch.push(first);
                    while batch.len() < DEFAULT_MAX_BATCH {
                        match rx.try_recv() {
                            Ok(item) => batch.push(item),
                            Err(_) => break,
                        }
                    }
                    let outcomes = execute_batch(&writer, &batch);
                    for (env, outcome) in batch.drain(..).zip(outcomes) {
                        let _ = env.reply.send(outcome);
                    }
                }
            })
            .expect("failed to spawn swarmoo-sqlite-writer thread");

        Self { tx }
    }

    pub(crate) async fn submit(&self, op: WriteOp) -> Result<OpOutcome> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Envelope {
                op,
                reply: reply_tx,
            })
            .await
            .map_err(|_| StoreError::WriterClosed)?;
        reply_rx.await.map_err(|_| StoreError::WriterClosed)
    }

    pub(crate) async fn submit_unit(&self, op: WriteOp) -> Result<()> {
        match self.submit(op).await? {
            OpOutcome::Unit(r) => r,
            _ => unreachable!("unexpected outcome for unit write"),
        }
    }

    pub(crate) async fn submit_cas(&self, op: WriteOp) -> Result<CasResult> {
        match self.submit(op).await? {
            OpOutcome::Cas(r) => r,
            _ => unreachable!("unexpected outcome for cas write"),
        }
    }

    pub(crate) async fn submit_enqueue(&self, op: WriteOp) -> Result<EnqueueResult> {
        match self.submit(op).await? {
            OpOutcome::Enqueue(r) => r,
            _ => unreachable!("unexpected outcome for enqueue write"),
        }
    }

    pub(crate) async fn submit_opt_event(&self, op: WriteOp) -> Result<Option<ScheduledEvent>> {
        match self.submit(op).await? {
            OpOutcome::OptEvent(r) => r,
            _ => unreachable!("unexpected outcome for opt_event write"),
        }
    }

    pub(crate) async fn submit_event(&self, op: WriteOp) -> Result<ScheduledEvent> {
        match self.submit(op).await? {
            OpOutcome::Event(r) => r,
            _ => unreachable!("unexpected outcome for event write"),
        }
    }

    pub(crate) async fn submit_inbox(&self, op: WriteOp) -> Result<InboxItem> {
        match self.submit(op).await? {
            OpOutcome::Inbox(r) => r,
            _ => unreachable!("unexpected outcome for inbox write"),
        }
    }

    pub(crate) async fn submit_count(&self, op: WriteOp) -> Result<usize> {
        match self.submit(op).await? {
            OpOutcome::Count(r) => r,
            _ => unreachable!("unexpected outcome for count write"),
        }
    }
}

fn execute_batch(writer: &Mutex<Connection>, batch: &[Envelope]) -> Vec<OpOutcome> {
    let mut conn = writer.lock();
    let tx = match conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => {
            let msg = e.to_string();
            return batch
                .iter()
                .map(|_| OpOutcome::Unit(Err(StoreError::Io(std::io::Error::other(msg.clone())))))
                .collect();
        }
    };

    let mut outcomes = Vec::with_capacity(batch.len());
    for env in batch {
        outcomes.push(execute_one(&tx, &env.op));
    }

    if let Err(e) = tx.commit() {
        let msg = e.to_string();
        return batch
            .iter()
            .map(|_| OpOutcome::Unit(Err(StoreError::Io(std::io::Error::other(msg.clone())))))
            .collect();
    }

    outcomes
}

fn execute_one(tx: &Transaction<'_>, op: &WriteOp) -> OpOutcome {
    match op {
        WriteOp::UpsertProject(p) => OpOutcome::Unit(upsert_project(tx, p)),
        WriteOp::UpsertBot(b) => OpOutcome::Unit(upsert_bot(tx, b)),
        WriteOp::UpdateBotState { bot_id, state } => {
            OpOutcome::Unit(update_bot_state(tx, bot_id, *state))
        }
        WriteOp::AppendChatMessage(m) => OpOutcome::Unit(append_chat_message(tx, m)),
        WriteOp::InsertInboxItem(item) => OpOutcome::Unit(insert_inbox_item(tx, item)),
        WriteOp::ResolveInboxItem { id, status } => {
            OpOutcome::Inbox(resolve_inbox_item(tx, id, *status))
        }
        WriteOp::UpsertTask(t) => OpOutcome::Unit(upsert_task(tx, t)),
        WriteOp::RecordCost(entry) => OpOutcome::Unit(record_cost(tx, entry)),
        WriteOp::UpsertMemoryEntry(entry) => OpOutcome::Unit(upsert_memory_entry(tx, entry)),
        WriteOp::DeleteMemoryEntry { id } => OpOutcome::Unit(delete_memory_entry(tx, id)),
        WriteOp::CasSetBlackboard {
            namespace,
            key,
            expected_version,
            value_json,
            updated_by,
        } => OpOutcome::Cas(cas_set_blackboard(
            tx,
            namespace,
            key,
            *expected_version,
            value_json,
            updated_by,
        )),
        WriteOp::EnqueueEvent(new) => OpOutcome::Enqueue(enqueue_event(tx, new)),
        WriteOp::DequeueNextEvent { now } => OpOutcome::OptEvent(dequeue_next_event(tx, *now)),
        WriteOp::CompleteEvent { id } => OpOutcome::Unit(complete_event(tx, id)),
        WriteOp::RequeueEvent { id } => OpOutcome::Count(requeue_event(tx, id)),
        WriteOp::FailEvent {
            id,
            now,
            max_attempts,
            base_backoff_secs,
        } => OpOutcome::Event(fail_event(tx, id, *now, *max_attempts, *base_backoff_secs)),
        WriteOp::RecoverProcessingEvents => OpOutcome::Count(recover_processing_events(tx)),
        WriteOp::Flush => OpOutcome::Unit(Ok(())),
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

fn enqueue_event(tx: &Transaction<'_>, new: &EventNew) -> Result<EnqueueResult> {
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

fn dequeue_next_event(tx: &Transaction<'_>, now: i64) -> Result<Option<ScheduledEvent>> {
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

fn complete_event(tx: &Transaction<'_>, id: &str) -> Result<()> {
    let changed = tx.execute(
        "UPDATE event_queue SET status = 'done' WHERE id = ?1",
        params![id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("event:{id}")));
    }
    Ok(())
}

fn requeue_event(tx: &Transaction<'_>, id: &str) -> Result<usize> {
    let changed = tx.execute(
        "UPDATE event_queue SET status = 'pending' WHERE id = ?1 AND status = 'processing'",
        params![id],
    )?;
    Ok(changed)
}

fn fail_event(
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

fn recover_processing_events(tx: &Transaction<'_>) -> Result<usize> {
    let count = tx.execute(
        "UPDATE event_queue SET status = 'pending' WHERE status = 'processing'",
        [],
    )?;
    Ok(count)
}

fn cas_set_blackboard(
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

fn upsert_project(tx: &Transaction<'_>, p: &Project) -> Result<()> {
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

fn upsert_bot(tx: &Transaction<'_>, b: &Bot) -> Result<()> {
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

fn update_bot_state(tx: &Transaction<'_>, bot_id: &str, state: BotState) -> Result<()> {
    let changed = tx.execute(
        "UPDATE bots SET state = ?1 WHERE id = ?2",
        params![enum_to_str(&state)?, bot_id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("bot:{bot_id}")));
    }
    Ok(())
}

fn append_chat_message(tx: &Transaction<'_>, m: &ChatMessage) -> Result<()> {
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

fn insert_inbox_item(tx: &Transaction<'_>, item: &InboxItem) -> Result<()> {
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

fn resolve_inbox_item(
    tx: &Transaction<'_>,
    id: &str,
    status: swarmoo_core::InboxStatus,
) -> Result<InboxItem> {
    let changed = tx.execute(
        "UPDATE inbox_items SET status = ?1 WHERE id = ?2",
        params![enum_to_str(&status)?, id],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("inbox:{id}")));
    }
    tx.query_row(
        "SELECT id, scope, target_bot_id, project_id, category, status,
                payload_json, pow_evidence_json, priority, created_at
         FROM inbox_items WHERE id = ?1",
        params![id],
        row_to_inbox_item,
    )?
}

fn record_cost(tx: &Transaction<'_>, entry: &CostLedgerEntry) -> Result<()> {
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

fn upsert_memory_entry(tx: &Transaction<'_>, entry: &MemoryEntry) -> Result<()> {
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

fn delete_memory_entry(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.execute("DELETE FROM memory_entries WHERE id = ?1", params![id])?;
    tx.execute("DELETE FROM memory_fts WHERE entry_id = ?1", params![id])?;
    Ok(())
}

fn upsert_task(tx: &Transaction<'_>, t: &BlackboardTask) -> Result<()> {
    tx.execute(
        "INSERT INTO blackboard_tasks (
            id, project_id, swarm_id, title, deps_json, assignee_bot_id,
            reviewer_bot_id, branch, status, pow_status, pow_evidence_json, review_rounds
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
        ON CONFLICT(id) DO UPDATE SET
            project_id = excluded.project_id,
            swarm_id = excluded.swarm_id,
            title = excluded.title,
            deps_json = excluded.deps_json,
            assignee_bot_id = excluded.assignee_bot_id,
            reviewer_bot_id = excluded.reviewer_bot_id,
            branch = excluded.branch,
            status = excluded.status,
            pow_status = excluded.pow_status,
            pow_evidence_json = excluded.pow_evidence_json,
            review_rounds = excluded.review_rounds",
        params![
            t.id,
            t.project_id,
            t.swarm_id,
            t.title,
            serde_json::to_string(&t.deps)?,
            t.assignee_bot_id,
            t.reviewer_bot_id,
            t.branch,
            enum_to_str(&t.status)?,
            t.pow_status,
            t.pow_evidence_json,
            i64::from(t.review_rounds),
        ],
    )?;
    Ok(())
}
