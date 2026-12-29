mod blackboard;
mod capabilities;
mod codec;
mod error;
mod orchestration_store;
mod queue;
mod records;
mod scheduler_store;
mod schema;
mod writer;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, params_from_iter, types::Value as SqlValue};
use swarmoo_core::{
    AssetLayer, AuditVerdict, BlackboardEntry, BlackboardTask, Bot, BotState, CapabilityBinding,
    ChatMessage, GenerationHandoff, InboxItem, InboxStatus, LedgerBucket, LedgerSummary,
    MemoryTier, MilestoneRecord, MilestoneStatus, OrchestrationGenerationRecord,
    OrchestrationRunDetail, OrchestrationRunStatus, OrchestrationRunSummary, Project,
    ProposedRatchet, ProposedRatchetStatus, ReviewReport, RiskLane, ScheduledEvent,
    ScopeLeaseRecord, SearchHit, SkillScriptTrust, SkillTelemetryRecord, SwarmBusMessage,
    SwarmStallRecord, TaskStatus, WorkerRunRecord, WorkerRunStatus,
};

pub use crate::blackboard::{
    CasResult, bot_namespace, issue_canonical_swarm_id, issue_canonical_task_id, issue_swarm_key,
    issue_task_key, project_namespace, swarm_namespace, validate_namespace,
};
pub use crate::capabilities::SkillScriptTrustRecord;
use crate::codec::{enum_to_str, opt_str_to_enum, str_to_enum};
pub use crate::error::{Result, StoreError};
pub use crate::orchestration_store::OrchestrationRunRecord;
pub use crate::queue::{EnqueueResult, EventNew};
pub use crate::records::{CostLedgerEntry, LedgerReport, MemoryEntry, UsageTotals, escape_fts5_query};
pub use crate::scheduler_store::ReconcileReport;
pub use crate::schema::SCHEMA_VERSION;
use crate::writer::{GroupCommitWriter, row_to_event, row_to_inbox_item};

const DEFAULT_READ_POOL_SIZE: usize = 4;

#[derive(Clone)]
pub struct SwarmooStore {
    db_path: PathBuf,
    writer: GroupCommitWriter,
    fallback_writer: Arc<Mutex<Connection>>,
    readers: Arc<Vec<Mutex<Connection>>>,
    read_idx: Arc<AtomicUsize>,
}

impl SwarmooStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_readers(path, DEFAULT_READ_POOL_SIZE)
    }

    pub fn open_with_readers(path: impl AsRef<Path>, reader_count: usize) -> Result<Self> {
        let db_path = path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let mut writer_conn = Connection::open(&db_path)?;
        let version: i32 = writer_conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap_or(0);
        match version {
            0 => {
                let has_tasks: i64 = writer_conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'blackboard_tasks'",
                    [],
                    |r| r.get(0),
                )?;
                if has_tasks > 0 {
                    schema::migrate_v1_to_v2(&mut writer_conn)?;
                    schema::migrate_v2_to_v3(&mut writer_conn)?;
                } else {
                    writer_conn.execute_batch(schema::INIT_SQL)?;
                }
            }
            1 => {
                schema::migrate_v1_to_v2(&mut writer_conn)?;
                schema::migrate_v2_to_v3(&mut writer_conn)?;
            }
            2 => schema::migrate_v2_to_v3(&mut writer_conn)?,
            _ => writer_conn.execute_batch(schema::WRITER_PRAGMA_SQL)?,
        }

        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            let reader = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            reader.execute_batch(schema::READER_PRAGMA_SQL)?;
            readers.push(Mutex::new(reader));
        }

        let fallback_writer = Arc::new(Mutex::new(writer_conn));
        let writer = GroupCommitWriter::spawn(Arc::clone(&fallback_writer));

        Ok(Self {
            db_path,
            writer,
            fallback_writer,
            readers: Arc::new(readers),
            read_idx: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub async fn flush(&self) -> Result<()> {
        self.writer.write(|_| Ok(())).await
    }

    fn reader(&self) -> parking_lot::MutexGuard<'_, Connection> {
        if self.readers.is_empty() {
            return self.fallback_writer.lock();
        }
        let idx = self.read_idx.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[idx].lock()
    }

    pub async fn upsert_project(&self, project: Project) -> Result<()> {
        self.writer
            .write(move |tx| writer::upsert_project(tx, &project))
            .await
    }

    pub async fn delete_project(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        let changed = self
            .writer
            .write(move |tx| writer::delete_project(tx, &id))
            .await?;
        Ok(changed > 0)
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>> {
        let conn = self.reader();
        conn.query_row(
            "SELECT id, name, primary_repo_path, readonly_repos_json,
                    safety_mode, jrpg_theme, template_source, config_json
             FROM projects WHERE id = ?1",
            params![id],
            row_to_project,
        )
        .optional()
        .map_err(StoreError::from)
        .and_then(|opt| opt.transpose())
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, name, primary_repo_path, readonly_repos_json,
                    safety_mode, jrpg_theme, template_source, config_json
             FROM projects ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], row_to_project)?;
        rows.map(|r| r?).collect()
    }

    pub async fn upsert_bot(&self, bot: Bot) -> Result<()> {
        self.writer
            .write(move |tx| writer::upsert_bot(tx, &bot))
            .await
    }

    pub async fn update_bot_state(&self, bot_id: &str, state: BotState) -> Result<()> {
        let bot_id = bot_id.to_owned();
        self.writer
            .write(move |tx| writer::update_bot_state(tx, &bot_id, state))
            .await
    }

    pub async fn delete_bot(&self, bot_id: &str) -> Result<bool> {
        let bot_id = bot_id.to_owned();
        let changed = self
            .writer
            .write(move |tx| writer::delete_bot(tx, &bot_id))
            .await?;
        Ok(changed > 0)
    }

    pub fn get_bot(&self, id: &str) -> Result<Option<Bot>> {
        let conn = self.reader();
        conn.query_row(
            "SELECT id, project_id, nickname, avatar_id, engine, role, model_slot,
                    safety_mode, account_profile, mcp_enabled, state, worktree_path, bare_profile
             FROM bots WHERE id = ?1",
            params![id],
            row_to_bot,
        )
        .optional()
        .map_err(StoreError::from)
        .and_then(|opt| opt.transpose())
    }

    pub fn list_bots(&self, project_id: Option<&str>) -> Result<Vec<Bot>> {
        let conn = self.reader();
        let mut out = Vec::new();
        if let Some(pid) = project_id {
            let mut stmt = conn.prepare_cached(
                "SELECT id, project_id, nickname, avatar_id, engine, role, model_slot,
                        safety_mode, account_profile, mcp_enabled, state, worktree_path, bare_profile
                 FROM bots WHERE project_id = ?1 ORDER BY id ASC",
            )?;
            for row in stmt.query_map(params![pid], row_to_bot)? {
                out.push(row??);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, project_id, nickname, avatar_id, engine, role, model_slot,
                        safety_mode, account_profile, mcp_enabled, state, worktree_path, bare_profile
                 FROM bots ORDER BY id ASC",
            )?;
            for row in stmt.query_map([], row_to_bot)? {
                out.push(row??);
            }
        }
        Ok(out)
    }

    pub async fn append_chat_message(&self, msg: ChatMessage) -> Result<()> {
        self.writer
            .write(move |tx| writer::append_chat_message(tx, &msg))
            .await
    }

    pub fn list_chat_messages(
        &self,
        project_id: &str,
        channel_id: &str,
        limit: usize,
    ) -> Result<Vec<ChatMessage>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, channel_id, sender_bot_id, priority, content, created_at
             FROM (
                 SELECT rowid AS rid, id, project_id, channel_id, sender_bot_id, priority, content, created_at
                 FROM chat_messages
                 WHERE project_id = ?1 AND channel_id = ?2
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?3
             )
             ORDER BY created_at ASC, rid ASC",
        )?;
        let rows = stmt.query_map(params![project_id, channel_id, limit as i64], |r| {
            Ok(ChatMessage {
                id: r.get(0)?,
                project_id: r.get(1)?,
                channel_id: r.get(2)?,
                sender_bot_id: r.get(3)?,
                priority: r.get(4)?,
                content: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        rows.map(|r| r.map_err(StoreError::from)).collect()
    }

    pub fn list_project_chat_messages(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<ChatMessage>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, channel_id, sender_bot_id, priority, content, created_at
             FROM chat_messages
             WHERE project_id = ?1
             ORDER BY created_at DESC, id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![project_id, limit as i64], |r| {
            Ok(ChatMessage {
                id: r.get(0)?,
                project_id: r.get(1)?,
                channel_id: r.get(2)?,
                sender_bot_id: r.get(3)?,
                priority: r.get(4)?,
                content: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        rows.map(|r| r.map_err(StoreError::from)).collect()
    }

    pub async fn insert_inbox_item(&self, item: InboxItem) -> Result<()> {
        self.writer
            .write(move |tx| writer::insert_inbox_item(tx, &item))
            .await
    }

    pub async fn resolve_inbox_item(&self, id: &str, status: InboxStatus) -> Result<InboxItem> {
        self.resolve_inbox_item_with_note(id, status, None).await
    }

    pub async fn resolve_inbox_item_with_note(
        &self,
        id: &str,
        status: InboxStatus,
        note: Option<String>,
    ) -> Result<InboxItem> {
        let id = id.to_owned();
        self.writer
            .write(move |tx| writer::resolve_inbox_item_with_note(tx, &id, status, note.as_deref()))
            .await
    }

    pub fn list_user_inbox(
        &self,
        project_id: Option<&str>,
        status: Option<InboxStatus>,
    ) -> Result<Vec<InboxItem>> {
        let conn = self.reader();
        let status_str = status.map(|s| enum_to_str(&s)).transpose()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, scope, target_bot_id, project_id, category, status,
                    payload_json, pow_evidence_json, priority, created_at
             FROM inbox_items
             WHERE scope = 'user'
               AND category IN ('decision', 'approval', 'blocker', 'deliverable')
               AND (?1 IS NULL OR project_id = ?1)
               AND (?2 IS NULL OR status = ?2)
             ORDER BY priority DESC, created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![project_id, status_str], row_to_inbox_item)?;
        rows.map(|r| r?).collect()
    }

    pub fn list_bot_inbox(
        &self,
        target_bot_id: &str,
        status: Option<InboxStatus>,
    ) -> Result<Vec<InboxItem>> {
        self.list_bot_inbox_filtered(None, Some(target_bot_id), status)
    }

    pub fn list_bot_inbox_filtered(
        &self,
        project_id: Option<&str>,
        target_bot_id: Option<&str>,
        status: Option<InboxStatus>,
    ) -> Result<Vec<InboxItem>> {
        let conn = self.reader();
        let status_str = status.map(|s| enum_to_str(&s)).transpose()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, scope, target_bot_id, project_id, category, status,
                    payload_json, pow_evidence_json, priority, created_at
             FROM inbox_items
             WHERE scope = 'bot'
               AND (?1 IS NULL OR project_id = ?1)
               AND (?2 IS NULL OR target_bot_id = ?2)
               AND (?3 IS NULL OR status = ?3)
             ORDER BY priority DESC, created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(
            params![project_id, target_bot_id, status_str],
            row_to_inbox_item,
        )?;
        rows.map(|r| r?).collect()
    }

    pub fn get_inbox_item(&self, id: &str) -> Result<Option<InboxItem>> {
        let conn = self.reader();
        conn.query_row(
            "SELECT id, scope, target_bot_id, project_id, category, status,
                    payload_json, pow_evidence_json, priority, created_at
             FROM inbox_items WHERE id = ?1",
            params![id],
            row_to_inbox_item,
        )
        .optional()
        .map_err(StoreError::from)
        .and_then(|opt| opt.transpose())
    }

    pub async fn cas_set_blackboard(
        &self,
        namespace: &str,
        key: &str,
        expected_version: u64,
        value_json: &str,
        updated_by: &str,
    ) -> Result<CasResult> {
        validate_namespace(namespace)?;
        let namespace = namespace.to_owned();
        let key = key.to_owned();
        let value_json = value_json.to_owned();
        let updated_by = updated_by.to_owned();
        self.writer
            .write(move |tx| {
                writer::cas_set_blackboard(
                    tx,
                    &namespace,
                    &key,
                    expected_version,
                    &value_json,
                    &updated_by,
                )
            })
            .await
    }

    pub fn get_blackboard(&self, namespace: &str, key: &str) -> Result<Option<BlackboardEntry>> {
        validate_namespace(namespace)?;
        let conn = self.reader();
        conn.query_row(
            "SELECT namespace, key, version, value_json, updated_by, updated_at
             FROM blackboard_entries WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
            row_to_blackboard_entry,
        )
        .optional()
        .map_err(StoreError::from)
    }

    pub fn list_blackboard(
        &self,
        namespace: &str,
        key_prefix: Option<&str>,
    ) -> Result<Vec<BlackboardEntry>> {
        validate_namespace(namespace)?;
        let conn = self.reader();
        let mut out = Vec::new();
        if let Some(prefix) = key_prefix {
            let escaped = prefix
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("{escaped}%");
            let mut stmt = conn.prepare_cached(
                "SELECT namespace, key, version, value_json, updated_by, updated_at
                 FROM blackboard_entries
                 WHERE namespace = ?1 AND key LIKE ?2 ESCAPE '\\'
                 ORDER BY key ASC",
            )?;
            for row in stmt.query_map(params![namespace, pattern], row_to_blackboard_entry)? {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT namespace, key, version, value_json, updated_by, updated_at
                 FROM blackboard_entries
                 WHERE namespace = ?1
                 ORDER BY key ASC",
            )?;
            for row in stmt.query_map(params![namespace], row_to_blackboard_entry)? {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn search_blackboard_terms(
        &self,
        namespace: &str,
        terms: &[String],
        limit: usize,
    ) -> Result<Vec<BlackboardEntry>> {
        validate_namespace(namespace)?;
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT namespace, key, version, value_json, updated_by, updated_at
             FROM blackboard_entries
             WHERE namespace = ?1",
        );
        let mut bind: Vec<SqlValue> = Vec::with_capacity(terms.len() + 2);
        bind.push(SqlValue::Text(namespace.to_owned()));
        for (idx, term) in terms.iter().enumerate() {
            let p = idx + 2;
            sql.push_str(&format!(
                " AND LOWER(key || ' ' || value_json) LIKE ?{p} ESCAPE '\\'"
            ));
            bind.push(SqlValue::Text(escape_like_contains(term)));
        }
        let lim_p = terms.len() + 2;
        sql.push_str(&format!(" ORDER BY key ASC LIMIT ?{lim_p}"));
        bind.push(SqlValue::Integer(limit as i64));

        let conn = self.reader();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bind), row_to_blackboard_entry)?;
        rows.map(|r| r.map_err(StoreError::from)).collect()
    }

    pub fn search_project_chat_terms(
        &self,
        project_id: &str,
        terms: &[String],
        limit: usize,
    ) -> Result<Vec<ChatMessage>> {
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT id, project_id, channel_id, sender_bot_id, priority, content, created_at
             FROM chat_messages
             WHERE project_id = ?1",
        );
        let mut bind: Vec<SqlValue> = Vec::with_capacity(terms.len() + 2);
        bind.push(SqlValue::Text(project_id.to_owned()));
        for (idx, term) in terms.iter().enumerate() {
            let p = idx + 2;
            sql.push_str(&format!(" AND LOWER(content) LIKE ?{p} ESCAPE '\\'"));
            bind.push(SqlValue::Text(escape_like_contains(term)));
        }
        let lim_p = terms.len() + 2;
        sql.push_str(&format!(" ORDER BY created_at DESC, id ASC LIMIT ?{lim_p}"));
        bind.push(SqlValue::Integer(limit as i64));

        let conn = self.reader();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bind), |r| {
            Ok(ChatMessage {
                id: r.get(0)?,
                project_id: r.get(1)?,
                channel_id: r.get(2)?,
                sender_bot_id: r.get(3)?,
                priority: r.get(4)?,
                content: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        rows.map(|r| r.map_err(StoreError::from)).collect()
    }

    pub fn search_cost_terms(
        &self,
        project_id: &str,
        terms: &[String],
        limit: usize,
    ) -> Result<Vec<CostLedgerEntry>> {
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = String::from(
            "SELECT id, project_id, bot_id, role, engine, model_slot,
                    duration_ms, turns, est_usage_json, reason, created_at
             FROM cost_ledger
             WHERE project_id = ?1",
        );
        let mut bind: Vec<SqlValue> = Vec::with_capacity(terms.len() + 2);
        bind.push(SqlValue::Text(project_id.to_owned()));
        for (idx, term) in terms.iter().enumerate() {
            let p = idx + 2;
            sql.push_str(&format!(
                " AND LOWER(bot_id || ' ' || reason || ' ' || est_usage_json) LIKE ?{p} ESCAPE '\\'"
            ));
            bind.push(SqlValue::Text(escape_like_contains(term)));
        }
        let lim_p = terms.len() + 2;
        sql.push_str(&format!(" ORDER BY created_at DESC, id ASC LIMIT ?{lim_p}"));
        bind.push(SqlValue::Integer(limit as i64));

        let conn = self.reader();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(bind), row_to_cost_entry)?;
        rows.map(|r| r?).collect()
    }

    pub async fn enqueue_event(&self, event: EventNew) -> Result<EnqueueResult> {
        self.writer
            .write(move |tx| writer::enqueue_event(tx, &event))
            .await
    }

    pub fn peek_dispatchable_events(&self, now: i64, limit: usize) -> Result<Vec<ScheduledEvent>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, dedup_key, kind, target_bot_id, priority,
                    payload_json, attempts, next_retry_at, status, created_at
             FROM event_queue
             WHERE status = 'pending' AND next_retry_at <= ?1
             ORDER BY priority DESC, created_at ASC, id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![now, limit as i64], row_to_event)?;
        rows.map(|r| r?).collect()
    }

    pub async fn claim_event(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        let changed = self
            .writer
            .write(move |tx| writer::claim_event(tx, &id))
            .await?;
        Ok(changed > 0)
    }

    pub async fn dequeue_next_event(&self, now: i64) -> Result<Option<ScheduledEvent>> {
        self.writer
            .write(move |tx| writer::dequeue_next_event(tx, now))
            .await
    }

    pub async fn complete_event(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.writer
            .write(move |tx| writer::complete_event(tx, &id))
            .await
    }

    pub async fn requeue_event(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        let changed = self
            .writer
            .write(move |tx| writer::requeue_event(tx, &id))
            .await?;
        Ok(changed > 0)
    }

    pub async fn fail_event(
        &self,
        id: &str,
        now: i64,
        max_attempts: u32,
        base_backoff_secs: i64,
    ) -> Result<ScheduledEvent> {
        let id = id.to_owned();
        self.writer
            .write(move |tx| writer::fail_event(tx, &id, now, max_attempts, base_backoff_secs))
            .await
    }

    pub async fn recover_processing_events(&self) -> Result<usize> {
        self.writer
            .write(|tx| writer::recover_processing_events(tx))
            .await
    }

    pub fn get_event(&self, id: &str) -> Result<Option<ScheduledEvent>> {
        let conn = self.reader();
        conn.query_row(
            "SELECT id, dedup_key, kind, target_bot_id, priority,
                    payload_json, attempts, next_retry_at, status, created_at
             FROM event_queue WHERE id = ?1",
            params![id],
            row_to_event,
        )
        .optional()
        .map_err(StoreError::from)
        .and_then(|opt| opt.transpose())
    }

    pub async fn record_cost(&self, entry: CostLedgerEntry) -> Result<()> {
        self.writer
            .write(move |tx| writer::record_cost(tx, &entry))
            .await
    }

    pub fn list_cost_entries(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CostLedgerEntry>> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, bot_id, role, engine, model_slot,
                    duration_ms, turns, est_usage_json, reason, created_at
             FROM cost_ledger
             WHERE (?1 IS NULL OR project_id = ?1)
             ORDER BY created_at DESC, id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![project_id, limit as i64], row_to_cost_entry)?;
        rows.map(|r| r?).collect()
    }

    pub fn ledger_summary(&self, project_id: Option<&str>) -> Result<LedgerSummary> {
        Ok(self.ledger_report(project_id)?.summary)
    }

    pub fn ledger_report(&self, project_id: Option<&str>) -> Result<LedgerReport> {
        let conn = self.reader();
        let mut stmt = conn.prepare_cached(
            "SELECT project_id, bot_id, role, model_slot, duration_ms, turns, est_usage_json, reason
             FROM cost_ledger
             WHERE (?1 IS NULL OR project_id = ?1)",
        )?;
        let mut total_turns = 0u64;
        let mut total_duration_ms = 0u64;
        let mut breaker_trips = 0u64;
        let mut est_usage = UsageTotals::default();
        let mut by_project: BTreeMap<String, LedgerBucket> = BTreeMap::new();
        let mut by_bot: BTreeMap<String, LedgerBucket> = BTreeMap::new();
        let mut by_slot: BTreeMap<String, LedgerBucket> = BTreeMap::new();
        let mut by_role: BTreeMap<String, LedgerBucket> = BTreeMap::new();

        let rows = stmt.query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for row in rows {
            let (proj, bot, role, slot, dur, turns, usage_json, reason) = row?;
            let dur = dur.max(0) as u64;
            let turns = turns.max(0) as u64;
            let breaker = u64::from(reason.to_ascii_lowercase().contains("breaker"));
            total_duration_ms = total_duration_ms.saturating_add(dur);
            total_turns = total_turns.saturating_add(turns);
            breaker_trips = breaker_trips.saturating_add(breaker);
            accumulate_usage(&mut est_usage, &usage_json);
            accumulate_bucket(&mut by_project, proj, turns, dur, breaker);
            accumulate_bucket(&mut by_bot, bot, turns, dur, breaker);
            accumulate_bucket(&mut by_slot, slot, turns, dur, breaker);
            accumulate_bucket(&mut by_role, role, turns, dur, breaker);
        }

        Ok(LedgerReport {
            summary: LedgerSummary {
                total_turns,
                total_duration_ms,
                breaker_trips,
                by_project: by_project.into_values().collect(),
                by_bot: by_bot.into_values().collect(),
                by_slot: by_slot.into_values().collect(),
            },
            by_role: by_role.into_values().collect(),
            est_usage,
        })
    }

    pub async fn upsert_memory_entry(&self, entry: MemoryEntry) -> Result<()> {
        self.writer
            .write(move |tx| writer::upsert_memory_entry(tx, &entry))
            .await
    }

    pub async fn delete_memory_entry(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.writer
            .write(move |tx| writer::delete_memory_entry(tx, &id))
            .await
    }

    pub fn list_memory_entries(
        &self,
        project_id: &str,
        tier: Option<MemoryTier>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>> {
        let conn = self.reader();
        let tier_str = tier.map(|t| enum_to_str(&t)).transpose()?;
        let mut stmt = conn.prepare_cached(
            "SELECT id, project_id, tier, ref_key, content, created_at
             FROM memory_entries
             WHERE project_id = ?1 AND (?2 IS NULL OR tier = ?2)
             ORDER BY created_at DESC, id ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![project_id, tier_str, limit as i64], row_to_memory_entry)?;
        rows.map(|r| r?).collect()
    }

    pub fn search_memory_fts(
        &self,
        project_id: &str,
        query: &str,
        tier: Option<MemoryTier>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let escaped = escape_fts5_query(query);
        if escaped.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.reader();
        let tier_str = tier.map(|t| enum_to_str(&t)).transpose()?;
        let mut stmt = conn.prepare_cached(
            "SELECT entry_id, tier, ref_key, snippet(memory_fts, 4, '[', ']', '...', 16), bm25(memory_fts)
             FROM memory_fts
             WHERE memory_fts MATCH ?1
               AND project_id = ?2
               AND (?3 IS NULL OR tier = ?3)
             ORDER BY bm25(memory_fts) ASC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![escaped, project_id, tier_str, limit as i64],
            |r| {
                let id: String = r.get(0)?;
                let tier_raw: String = r.get(1)?;
                let ref_key: String = r.get(2)?;
                let snippet: String = r.get(3)?;
                let score: f64 = r.get(4)?;
                Ok((id, tier_raw, ref_key, snippet, score))
            },
        )?;
        let mut hits = Vec::new();
        for row in rows {
            let (id, tier_raw, ref_key, snippet, score) = row?;
            hits.push(SearchHit {
                id,
                tier: str_to_enum(&tier_raw)?,
                ref_key,
                snippet,
                score,
            });
        }
        Ok(hits)
    }

    pub async fn upsert_task(&self, task: BlackboardTask) -> Result<()> {
        self.writer
            .write(move |tx| scheduler_store::upsert_task(tx, &task))
            .await
    }

    pub async fn delete_task(&self, task_id: &str) -> Result<bool> {
        let task_id = task_id.to_owned();
        let changed = self
            .writer
            .write(move |tx| scheduler_store::delete_task(tx, &task_id))
            .await?;
        Ok(changed > 0)
    }

    pub async fn update_task_progress(
        &self,
        task_id: &str,
        status: TaskStatus,
        review_rounds: u32,
        ratchet_attempts: u32,
        review_reports: Vec<ReviewReport>,
        winner_run_id: Option<String>,
    ) -> Result<()> {
        let task_id = task_id.to_owned();
        self.writer
            .write(move |tx| {
                scheduler_store::update_task_progress(
                    tx,
                    &task_id,
                    status,
                    review_rounds,
                    ratchet_attempts,
                    &review_reports,
                    winner_run_id.as_deref(),
                )
            })
            .await
    }

    pub fn get_task(&self, id: &str) -> Result<Option<BlackboardTask>> {
        let conn = self.reader();
        scheduler_store::get_task(&conn, id)
    }

    pub fn list_tasks(&self, project_id: Option<&str>) -> Result<Vec<BlackboardTask>> {
        self.list_tasks_filtered(project_id, None, None, None, None)
    }

    pub fn list_tasks_filtered(
        &self,
        project_id: Option<&str>,
        status: Option<TaskStatus>,
        lane: Option<RiskLane>,
        task_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<BlackboardTask>> {
        let conn = self.reader();
        scheduler_store::list_tasks_filtered(&conn, project_id, status, lane, task_id, limit)
    }

    pub fn list_tasks_by_orchestration(
        &self,
        orchestration_run_id: &str,
        milestone_id: Option<&str>,
    ) -> Result<Vec<BlackboardTask>> {
        let conn = self.reader();
        scheduler_store::list_tasks_by_orchestration(&conn, orchestration_run_id, milestone_id)
    }

    pub async fn upsert_worker_run(&self, run: WorkerRunRecord) -> Result<()> {
        self.writer
            .write(move |tx| scheduler_store::upsert_worker_run(tx, &run))
            .await
    }

    pub fn get_worker_run(&self, run_id: &str) -> Result<Option<WorkerRunRecord>> {
        let conn = self.reader();
        scheduler_store::get_worker_run(&conn, run_id)
    }

    pub fn list_worker_runs(
        &self,
        project_id: Option<&str>,
        task_id: Option<&str>,
        status: Option<WorkerRunStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<WorkerRunRecord>> {
        self.list_worker_runs_filtered(project_id, task_id, None, status, limit)
    }

    pub fn list_worker_runs_filtered(
        &self,
        project_id: Option<&str>,
        task_id: Option<&str>,
        orchestration_run_id: Option<&str>,
        status: Option<WorkerRunStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<WorkerRunRecord>> {
        let conn = self.reader();
        scheduler_store::list_worker_runs_filtered(
            &conn,
            project_id,
            task_id,
            orchestration_run_id,
            status,
            limit,
        )
    }

    pub async fn acquire_scope_lease(&self, lease: ScopeLeaseRecord) -> Result<()> {
        self.writer
            .write(move |tx| scheduler_store::acquire_scope_lease(tx, &lease))
            .await
    }

    pub async fn release_scope_lease(&self, task_id: &str) -> Result<bool> {
        let task_id = task_id.to_owned();
        let changed = self
            .writer
            .write(move |tx| scheduler_store::release_scope_lease(tx, &task_id))
            .await?;
        Ok(changed > 0)
    }

    pub fn get_scope_lease_by_task(&self, task_id: &str) -> Result<Option<ScopeLeaseRecord>> {
        let conn = self.reader();
        scheduler_store::get_scope_lease_by_task(&conn, task_id)
    }

    pub fn list_scope_leases(&self, project_id: Option<&str>) -> Result<Vec<ScopeLeaseRecord>> {
        let conn = self.reader();
        scheduler_store::list_scope_leases(&conn, project_id)
    }

    pub async fn reconcile_crashed_runs_and_leases(
        &self,
        finished_at: i64,
    ) -> Result<ReconcileReport> {
        self.writer
            .write(move |tx| scheduler_store::reconcile_crashed_runs_and_leases(tx, finished_at))
            .await
    }

    pub async fn upsert_capability_binding(
        &self,
        binding: CapabilityBinding,
    ) -> Result<CapabilityBinding> {
        self.writer
            .write(move |tx| capabilities::upsert_binding(tx, &binding))
            .await
    }

    pub async fn delete_capability_binding(&self, binding_id: &str) -> Result<bool> {
        let binding_id = binding_id.to_owned();
        let changed = self
            .writer
            .write(move |tx| capabilities::delete_binding(tx, &binding_id))
            .await?;
        Ok(changed > 0)
    }

    pub fn list_capability_bindings(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<CapabilityBinding>> {
        let conn = self.reader();
        capabilities::list_bindings(&conn, project_id)
    }

    pub async fn set_skill_script_trust(
        &self,
        skill_id: &str,
        layer: AssetLayer,
        scripts_tree_sha256: &str,
        trusted: bool,
        updated_by: &str,
        updated_at: i64,
    ) -> Result<()> {
        let skill_id = skill_id.to_owned();
        let digest = scripts_tree_sha256.to_owned();
        let updated_by = updated_by.to_owned();
        self.writer
            .write(move |tx| {
                capabilities::set_script_trust(
                    tx,
                    &skill_id,
                    layer,
                    &digest,
                    trusted,
                    &updated_by,
                    updated_at,
                )
            })
            .await
    }

    pub fn get_skill_script_trust(
        &self,
        skill_id: &str,
        layer: AssetLayer,
    ) -> Result<Option<SkillScriptTrustRecord>> {
        let conn = self.reader();
        capabilities::get_script_trust(&conn, skill_id, layer)
    }

    pub fn list_skill_script_trust(&self) -> Result<Vec<SkillScriptTrustRecord>> {
        let conn = self.reader();
        capabilities::list_script_trust(&conn)
    }

    pub fn effective_skill_script_trust(
        &self,
        skill_id: &str,
        layer: AssetLayer,
        current_scripts_tree_sha256: &str,
    ) -> Result<SkillScriptTrust> {
        let conn = self.reader();
        capabilities::effective_script_trust(
            &conn,
            skill_id,
            layer,
            current_scripts_tree_sha256,
        )
    }

    pub async fn record_skill_hit(
        &self,
        skill_id: &str,
        caller_id: Option<String>,
        used_at: i64,
    ) -> Result<SkillTelemetryRecord> {
        let skill_id = skill_id.to_owned();
        self.writer
            .write(move |tx| {
                capabilities::record_skill_hit(tx, &skill_id, caller_id.as_deref(), used_at)
            })
            .await
    }

    pub fn get_skill_telemetry(&self, skill_id: &str) -> Result<Option<SkillTelemetryRecord>> {
        let conn = self.reader();
        capabilities::get_skill_telemetry(&conn, skill_id)
    }

    pub fn list_skill_telemetry(
        &self,
        skill_id: Option<&str>,
        caller_id: Option<&str>,
    ) -> Result<Vec<SkillTelemetryRecord>> {
        let conn = self.reader();
        capabilities::list_skill_telemetry(&conn, skill_id, caller_id)
    }

    pub async fn upsert_orchestration_run(&self, run: OrchestrationRunRecord) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_run(tx, &run))
            .await
    }

    pub async fn add_orchestration_run_tokens(
        &self,
        run_id: String,
        input_tokens: u64,
        output_tokens: u64,
        updated_at: i64,
    ) -> Result<()> {
        self.writer
            .write(move |tx| {
                orchestration_store::add_run_tokens(
                    tx,
                    &run_id,
                    input_tokens,
                    output_tokens,
                    updated_at,
                )
            })
            .await
    }

    pub fn get_orchestration_run(&self, run_id: &str) -> Result<Option<OrchestrationRunRecord>> {
        let conn = self.reader();
        orchestration_store::get_run(&conn, run_id)
    }

    pub fn list_orchestration_runs(
        &self,
        project_id: Option<&str>,
        status: Option<OrchestrationRunStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<OrchestrationRunRecord>> {
        let conn = self.reader();
        orchestration_store::list_runs(&conn, project_id, status, limit)
    }

    pub fn list_orchestration_run_summaries(
        &self,
        project_id: Option<&str>,
        status: Option<OrchestrationRunStatus>,
        limit: Option<usize>,
    ) -> Result<Vec<OrchestrationRunSummary>> {
        let conn = self.reader();
        orchestration_store::list_run_summaries(&conn, project_id, status, limit)
    }

    pub fn get_orchestration_run_detail(
        &self,
        run_id: &str,
        external_artifacts_dir: Option<PathBuf>,
    ) -> Result<Option<OrchestrationRunDetail>> {
        let conn = self.reader();
        orchestration_store::get_run_detail(&conn, run_id, external_artifacts_dir)
    }

    pub async fn upsert_orchestration_milestone(&self, milestone: MilestoneRecord) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_milestone(tx, &milestone))
            .await
    }

    pub fn get_orchestration_milestone(
        &self,
        run_id: &str,
        milestone_id: &str,
    ) -> Result<Option<MilestoneRecord>> {
        let conn = self.reader();
        orchestration_store::get_milestone(&conn, run_id, milestone_id)
    }

    pub fn list_orchestration_milestones(&self, run_id: &str) -> Result<Vec<MilestoneRecord>> {
        let conn = self.reader();
        orchestration_store::list_milestones(&conn, run_id)
    }

    pub async fn upsert_orchestration_generation(
        &self,
        generation: OrchestrationGenerationRecord,
    ) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_generation(tx, &generation))
            .await
    }

    pub fn get_orchestration_generation(
        &self,
        run_id: &str,
        generation: u32,
    ) -> Result<Option<OrchestrationGenerationRecord>> {
        let conn = self.reader();
        orchestration_store::get_generation(&conn, run_id, generation)
    }

    pub fn list_orchestration_generations(
        &self,
        run_id: &str,
    ) -> Result<Vec<OrchestrationGenerationRecord>> {
        let conn = self.reader();
        orchestration_store::list_generations(&conn, run_id)
    }

    pub async fn insert_generation_handoff(&self, handoff: GenerationHandoff) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::insert_handoff(tx, &handoff))
            .await
    }

    pub fn get_generation_handoff(&self, handoff_id: &str) -> Result<Option<GenerationHandoff>> {
        let conn = self.reader();
        orchestration_store::get_handoff(&conn, handoff_id)
    }

    pub fn get_latest_rotation_handoff(&self, run_id: &str) -> Result<Option<GenerationHandoff>> {
        let conn = self.reader();
        orchestration_store::get_latest_rotation_handoff(&conn, run_id)
    }

    pub fn get_rotation_handoff_for_generation(
        &self,
        run_id: &str,
        generation_to: u32,
    ) -> Result<Option<GenerationHandoff>> {
        let conn = self.reader();
        orchestration_store::get_rotation_handoff_for_generation(&conn, run_id, generation_to)
    }

    pub fn list_generation_handoffs(
        &self,
        run_id: &str,
        include_failover: bool,
    ) -> Result<Vec<GenerationHandoff>> {
        let conn = self.reader();
        orchestration_store::list_handoffs(&conn, run_id, include_failover)
    }

    pub async fn upsert_audit_verdict(&self, verdict: AuditVerdict) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_audit_verdict(tx, &verdict))
            .await
    }

    pub fn get_audit_verdict(&self, verdict_id: &str) -> Result<Option<AuditVerdict>> {
        let conn = self.reader();
        orchestration_store::get_audit_verdict(&conn, verdict_id)
    }

    pub fn list_audit_verdicts(
        &self,
        run_id: &str,
        milestone_scope: Option<&str>,
        include_superseded: bool,
    ) -> Result<Vec<AuditVerdict>> {
        let conn = self.reader();
        orchestration_store::list_audit_verdicts(&conn, run_id, milestone_scope, include_superseded)
    }

    pub async fn supersede_audit_verdicts(
        &self,
        run_id: &str,
        milestone_scope: &str,
        audit_attempt: Option<u32>,
    ) -> Result<usize> {
        let run_id = run_id.to_owned();
        let milestone_scope = milestone_scope.to_owned();
        self.writer
            .write(move |tx| {
                orchestration_store::supersede_audit_verdicts(
                    tx,
                    &run_id,
                    &milestone_scope,
                    audit_attempt,
                )
            })
            .await
    }

    pub async fn upsert_proposed_ratchet(&self, ratchet: ProposedRatchet) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_proposed_ratchet(tx, &ratchet))
            .await
    }

    pub fn get_proposed_ratchet(&self, id: &str) -> Result<Option<ProposedRatchet>> {
        let conn = self.reader();
        orchestration_store::get_proposed_ratchet(&conn, id)
    }

    pub fn list_proposed_ratchets(
        &self,
        run_id: &str,
        status: Option<ProposedRatchetStatus>,
    ) -> Result<Vec<ProposedRatchet>> {
        let conn = self.reader();
        orchestration_store::list_proposed_ratchets(&conn, run_id, status)
    }

    pub async fn upsert_swarm_stall_record(&self, record: SwarmStallRecord) -> Result<()> {
        self.writer
            .write(move |tx| orchestration_store::upsert_stall_record(tx, &record))
            .await
    }

    pub fn get_swarm_stall_record(&self, fingerprint: &str) -> Result<Option<SwarmStallRecord>> {
        let conn = self.reader();
        orchestration_store::get_stall_record(&conn, fingerprint)
    }

    pub fn list_swarm_stall_records(
        &self,
        run_id: &str,
        escalated: Option<bool>,
    ) -> Result<Vec<SwarmStallRecord>> {
        let conn = self.reader();
        orchestration_store::list_stall_records(&conn, run_id, escalated)
    }

    pub async fn delete_swarm_stall_record(&self, fingerprint: &str) -> Result<bool> {
        let fingerprint = fingerprint.to_owned();
        let changed = self
            .writer
            .write(move |tx| orchestration_store::delete_stall_record(tx, &fingerprint))
            .await?;
        Ok(changed > 0)
    }

    pub async fn record_audit_verdict_and_update_milestone(
        &self,
        verdict: AuditVerdict,
        milestone_id: &str,
        new_status: MilestoneStatus,
        audit_attempts: Option<u32>,
        checkpoint_commit_sha: Option<String>,
        updated_at: i64,
    ) -> Result<()> {
        let milestone_id = milestone_id.to_owned();
        self.writer
            .write(move |tx| {
                orchestration_store::record_audit_verdict_and_update_milestone(
                    tx,
                    &verdict,
                    &milestone_id,
                    new_status,
                    audit_attempts,
                    checkpoint_commit_sha.as_deref(),
                    updated_at,
                )
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn approve_plan_and_resolve_inbox(
        &self,
        run_id: &str,
        milestones: Vec<MilestoneRecord>,
        next_run_status: OrchestrationRunStatus,
        bump_audit_config_version: bool,
        inbox_item_id: Option<String>,
        inbox_status: InboxStatus,
        resolution_note: Option<String>,
        updated_at: i64,
    ) -> Result<Option<InboxItem>> {
        let run_id = run_id.to_owned();
        self.writer
            .write(move |tx| {
                orchestration_store::approve_plan_and_resolve_inbox(
                    tx,
                    &run_id,
                    &milestones,
                    next_run_status,
                    bump_audit_config_version,
                    inbox_item_id.as_deref(),
                    inbox_status,
                    resolution_note.as_deref(),
                    updated_at,
                )
            })
            .await
    }

    pub async fn resolve_proposed_ratchet_and_inbox(
        &self,
        ratchet_id: &str,
        status: ProposedRatchetStatus,
        resolved_by: &str,
        resolved_at: i64,
        bump_run_audit_config_version: bool,
        resolution_note: Option<String>,
    ) -> Result<(ProposedRatchet, Option<InboxItem>)> {
        let ratchet_id = ratchet_id.to_owned();
        let resolved_by = resolved_by.to_owned();
        self.writer
            .write(move |tx| {
                orchestration_store::resolve_proposed_ratchet_and_inbox(
                    tx,
                    &ratchet_id,
                    status,
                    &resolved_by,
                    resolved_at,
                    bump_run_audit_config_version,
                    resolution_note.as_deref(),
                )
            })
            .await
    }

    pub async fn commit_generation_handoff_and_transition(
        &self,
        handoff: GenerationHandoff,
        end_generation_at: Option<i64>,
        next_generation: Option<OrchestrationGenerationRecord>,
        next_run_status: Option<OrchestrationRunStatus>,
        updated_at: i64,
    ) -> Result<()> {
        self.writer
            .write(move |tx| {
                orchestration_store::commit_generation_handoff_and_transition(
                    tx,
                    &handoff,
                    end_generation_at,
                    next_generation.as_ref(),
                    next_run_status,
                    updated_at,
                )
            })
            .await
    }

    pub async fn append_swarm_bus_message(&self, msg: SwarmBusMessage) -> Result<SwarmBusMessage> {
        self.writer
            .write(move |tx| orchestration_store::append_swarm_bus_message(tx, &msg))
            .await
    }

    pub async fn ack_swarm_bus_message(
        &self,
        run_id: &str,
        seq: u64,
        actor_id: &str,
        acked_at: i64,
    ) -> Result<bool> {
        let run_id = run_id.to_owned();
        let actor_id = actor_id.to_owned();
        let changed = self
            .writer
            .write(move |tx| {
                orchestration_store::ack_swarm_bus_message(tx, &run_id, seq, &actor_id, acked_at)
            })
            .await?;
        Ok(changed > 0)
    }

    pub fn list_swarm_bus_messages(
        &self,
        run_id: &str,
        channel: Option<&str>,
        after_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<Vec<SwarmBusMessage>> {
        let conn = self.reader();
        orchestration_store::list_swarm_bus_messages(&conn, run_id, channel, after_seq, limit)
    }
}

fn row_to_project(r: &Row<'_>) -> rusqlite::Result<Result<Project>> {
    let id: String = r.get(0)?;
    let name: String = r.get(1)?;
    let primary_repo_path: String = r.get(2)?;
    let readonly_repos_json: String = r.get(3)?;
    let safety_mode: String = r.get(4)?;
    let jrpg_theme: String = r.get(5)?;
    let template_source: Option<String> = r.get(6)?;
    let config_json: String = r.get(7)?;
    Ok((|| {
        let readonly_repos: Vec<String> = serde_json::from_str(&readonly_repos_json)?;
        Ok(Project {
            id,
            name,
            primary_repo_path: PathBuf::from(primary_repo_path),
            readonly_repos: readonly_repos.into_iter().map(PathBuf::from).collect(),
            safety_mode: str_to_enum(&safety_mode)?,
            jrpg_theme: str_to_enum(&jrpg_theme)?,
            template_source,
            config_json: serde_json::from_str(&config_json)?,
        })
    })())
}

fn row_to_bot(r: &Row<'_>) -> rusqlite::Result<Result<Bot>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let nickname: String = r.get(2)?;
    let avatar_id: String = r.get(3)?;
    let engine: String = r.get(4)?;
    let role: String = r.get(5)?;
    let model_slot: String = r.get(6)?;
    let safety_mode: Option<String> = r.get(7)?;
    let account_profile: Option<String> = r.get(8)?;
    let mcp_enabled: i64 = r.get(9)?;
    let state: String = r.get(10)?;
    let worktree_path: Option<String> = r.get(11)?;
    let bare_profile: i64 = r.get(12)?;
    Ok((|| {
        Ok(Bot {
            id,
            project_id,
            nickname,
            avatar_id,
            engine: str_to_enum(&engine)?,
            role: str_to_enum(&role)?,
            model_slot: str_to_enum(&model_slot)?,
            safety_mode: opt_str_to_enum(safety_mode)?,
            account_profile,
            mcp_enabled: mcp_enabled != 0,
            state: str_to_enum(&state)?,
            worktree_path: worktree_path.map(PathBuf::from),
            bare_profile: bare_profile != 0,
        })
    })())
}

fn row_to_cost_entry(r: &Row<'_>) -> rusqlite::Result<Result<CostLedgerEntry>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let bot_id: String = r.get(2)?;
    let role: String = r.get(3)?;
    let engine: String = r.get(4)?;
    let model_slot: String = r.get(5)?;
    let duration_ms: i64 = r.get(6)?;
    let turns: i64 = r.get(7)?;
    let est_usage_json: String = r.get(8)?;
    let reason: String = r.get(9)?;
    let created_at: i64 = r.get(10)?;
    Ok((|| {
        Ok(CostLedgerEntry {
            id,
            project_id,
            bot_id,
            role: str_to_enum(&role)?,
            engine: str_to_enum(&engine)?,
            model_slot: str_to_enum(&model_slot)?,
            duration_ms: duration_ms.max(0) as u64,
            turns: turns.max(0) as u64,
            est_usage_json,
            reason,
            created_at,
        })
    })())
}

fn row_to_memory_entry(r: &Row<'_>) -> rusqlite::Result<Result<MemoryEntry>> {
    let id: String = r.get(0)?;
    let project_id: String = r.get(1)?;
    let tier: String = r.get(2)?;
    let ref_key: String = r.get(3)?;
    let content: String = r.get(4)?;
    let created_at: i64 = r.get(5)?;
    Ok((|| {
        Ok(MemoryEntry {
            id,
            project_id,
            tier: str_to_enum(&tier)?,
            ref_key,
            content,
            created_at,
        })
    })())
}

fn accumulate_bucket(
    map: &mut BTreeMap<String, LedgerBucket>,
    key: String,
    turns: u64,
    dur: u64,
    breaker: u64,
) {
    let bucket = map.entry(key.clone()).or_insert(LedgerBucket {
        key,
        turns: 0,
        duration_ms: 0,
        breaker_trips: 0,
    });
    bucket.turns = bucket.turns.saturating_add(turns);
    bucket.duration_ms = bucket.duration_ms.saturating_add(dur);
    bucket.breaker_trips = bucket.breaker_trips.saturating_add(breaker);
}

fn accumulate_usage(totals: &mut UsageTotals, usage_json: &str) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(usage_json) else {
        return;
    };
    totals.input_tokens = totals
        .input_tokens
        .saturating_add(val.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0));
    totals.output_tokens = totals
        .output_tokens
        .saturating_add(val.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0));
    if let Some(cost) = val.get("estimated_cost_usd").and_then(|v| v.as_f64()) {
        totals.estimated_cost_usd += cost;
    }
}

fn escape_like_contains(term: &str) -> String {
    let escaped = term
        .to_ascii_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn row_to_blackboard_entry(r: &Row<'_>) -> rusqlite::Result<BlackboardEntry> {
    let version: i64 = r.get(2)?;
    Ok(BlackboardEntry {
        namespace: r.get(0)?,
        key: r.get(1)?,
        version: version.max(0) as u64,
        value_json: r.get(3)?,
        updated_by: r.get(4)?,
        updated_at: r.get(5)?,
    })
}
