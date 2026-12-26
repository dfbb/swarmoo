use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use swarmoo_cli_adapter::{
    CliCapabilities, ProfileSpec, PromptTransition, SUBMIT_DELAY, build_launch_plan,
};
use swarmoo_core::{
    BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage, Config, EngineKind,
    EventStatus, InboxCategory, InboxItem, InboxNew, InboxScope, InboxStatus, IpcEvent,
    IpcRequest, IpcResponse, ModelSlot, ModelTieringConfig, PRIORITY_ADMIN, PRIORITY_HUMAN,
    PRIORITY_WORKER, PowEvidence, Project, ProjectSpec, QuotaSnapshot,
    SafetyMode, SleepytokenTickResult, SwarmooPaths, TaskSpec, TaskStatus, WorkspaceSnapshot, i18n,
};
use swarmoo_memory::{
    DEFAULT_ROTATION_THRESHOLD, HandoffInput, build_handoff_md, evaluate_rotation, search_cold,
    search_warm,
};
use swarmoo_prompts::{
    PromptRegistry, ProjectExportSource, TemplateBotExport, WorkspaceTemplate,
    export_project_template, import_project_template,
};
use swarmoo_pty::{PtyOutputMsg, PtySize, PtySpawnOpts};
use swarmoo_quota::{
    CustomSummarizerClient, HandoffRequest, OsProbeEnv, ProbeEnv, RateLimitMatcher,
    ResetHookScheduler, SleepytokenContext, collect_candidates, evaluate_trigger,
    merge_project_tiering, needs_handoff, probe_all, resolve_slot_for_engine, select_handoff,
    validate_tiering,
};
use swarmoo_store::{
    CasResult, CostLedgerEntry, EventNew, SwarmooStore, bot_namespace, issue_canonical_task_id,
    project_namespace,
};
use swarmoo_tunnel::{DefaultTunnelBackend, TunnelBackend};
use swarmoo_vt::{OscEvent, Terminal};
use swarmoo_worktree::{
    CommandContext, CommandVerdict, DEFAULT_SHIM_TOOLS, PolicyMode, WorktreeCreateOptions,
    WorktreeManager, WorkspaceConfig, bootstrap_workspace, build_shim_env, check_write_allowlist,
    evaluate_command, generate_shims, run_git, safe_git_command,
};
use tokio::sync::{broadcast, oneshot, watch};
use uuid::Uuid;

use crate::bot_session::{
    BotRuntime, DEFAULT_COLS, DEFAULT_ROWS, DeliverOutcome, deliver_to_session,
    detect_worktree_branch, discover_handoff_candidates, extract_error_fingerprint,
    materialize_hot_context_for_bot, materialize_hot_context_full, maybe_summarize_handoff,
    release_inhibition, reset_runtime_after_rotation,
};
use crate::debug_api::DebugApiConfig;
use crate::pty_backend::{NativePtyBackend, PtyBackend, PtySession};
use crate::remote::RemoteActor;
use crate::service::AntiSleepController;

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const EVENT_LOG_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub seq: u64,
    pub event: IpcEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotTerminalView {
    pub bot_id: String,
    pub nickname: String,
    pub engine: EngineKind,
    pub state: BotState,
    pub running: bool,
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub is_alt_screen: bool,
    pub scrollback_len: usize,
    pub screen: String,
    pub lines: Vec<String>,
    pub ansi_replay: String,
}

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub submit_delay: Duration,
    pub breaker_max_errors: u32,
    pub breaker_max_turns: u32,
    pub breaker_stall_secs: i64,
    pub context_budget_tokens: usize,
    pub boot_ready_timeout: Duration,
    pub post_delivery_grace: Duration,
    pub enable_os_inhibit: bool,
    pub debug_api: DebugApiConfig,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            submit_delay: SUBMIT_DELAY,
            breaker_max_errors: 3,
            breaker_max_turns: 40,
            breaker_stall_secs: 300,
            context_budget_tokens: 100_000,
            boot_ready_timeout: Duration::from_secs(5),
            post_delivery_grace: Duration::from_millis(1500),
            enable_os_inhibit: true,
            debug_api: DebugApiConfig::from_env(),
        }
    }
}

pub struct DaemonDeps {
    pub pty_backend: Arc<dyn PtyBackend>,
    pub probe_env: Arc<dyn ProbeEnv>,
    pub tunnel_backend: Arc<dyn TunnelBackend>,
    pub remote_bind_addr: Option<String>,
    pub options: DaemonOptions,
}

impl Default for DaemonDeps {
    fn default() -> Self {
        Self {
            pty_backend: Arc::new(NativePtyBackend),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: None,
            options: DaemonOptions::default(),
        }
    }
}

pub struct DaemonCore {
    paths: SwarmooPaths,
    store: SwarmooStore,
    worktrees: WorktreeManager,
    prompts: PromptRegistry,
    pty_backend: Arc<dyn PtyBackend>,
    probe_env: Arc<dyn ProbeEnv>,
    remote: Arc<RemoteActor>,
    summarizer: Option<CustomSummarizerClient>,
    options: DaemonOptions,
    rt_handle: Option<tokio::runtime::Handle>,
    config: Mutex<Config>,
    last_quota: Mutex<QuotaSnapshot>,
    reset_scheduler: Mutex<ResetHookScheduler>,
    next_session_id: AtomicU64,
    sessions: Mutex<HashMap<String, BotRuntime>>,
    pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    preempted_bots: Mutex<HashSet<String>>,
    rate_matcher: RateLimitMatcher,
    anti_sleep: AntiSleepController,
    event_seq: AtomicU64,
    event_log: Mutex<VecDeque<EventRecord>>,
    event_tx: broadcast::Sender<IpcEvent>,
    shutdown_tx: watch::Sender<bool>,
}

impl DaemonCore {
    pub async fn init(
        paths: SwarmooPaths,
        deps: DaemonDeps,
        shutdown_tx: watch::Sender<bool>,
    ) -> anyhow::Result<Arc<Self>> {
        paths.ensure_dirs()?;
        let config = Config::load_from(&paths.config_file())?;
        let store = SwarmooStore::open(paths.db_file())?;
        let _recovered = store.recover_processing_events().await?;
        let _ = fs::write(paths.pid_file(), std::process::id().to_string());

        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let worktrees = WorktreeManager::new(paths.clone());
        let prompts = PromptRegistry::new(paths.clone());

        let enable_os_inhibit = deps.options.enable_os_inhibit;
        let remote = Arc::new(RemoteActor::with_backend(
            deps.remote_bind_addr,
            deps.tunnel_backend,
        ));
        let core = Arc::new(Self {
            paths,
            store,
            worktrees,
            prompts,
            pty_backend: deps.pty_backend,
            probe_env: deps.probe_env,
            remote,
            summarizer: CustomSummarizerClient::new().ok(),
            options: deps.options,
            rt_handle: tokio::runtime::Handle::try_current().ok(),
            config: Mutex::new(config),
            last_quota: Mutex::new(QuotaSnapshot::default()),
            reset_scheduler: Mutex::new(ResetHookScheduler::new()),
            next_session_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            preempted_bots: Mutex::new(HashSet::new()),
            rate_matcher: RateLimitMatcher::new(&[]),
            anti_sleep: AntiSleepController::new(enable_os_inhibit),
            event_seq: AtomicU64::new(0),
            event_log: Mutex::new(VecDeque::with_capacity(EVENT_LOG_CAPACITY)),
            event_tx,
            shutdown_tx,
        });
        core.restore_active_sessions().await;
        Ok(core)
    }

    async fn restore_active_sessions(self: &Arc<Self>) {
        let Ok(bots) = self.store.list_bots(None) else {
            return;
        };
        for bot in bots {
            if matches!(bot.state, BotState::Done | BotState::Error) {
                continue;
            }
            let branch = bot
                .worktree_path
                .as_deref()
                .and_then(detect_worktree_branch);
            let _ = self.attach_runtime_session(
                &bot,
                bot.role.is_read_only(),
                bot.worktree_path.clone(),
                branch,
                self.store
                    .get_project(&bot.project_id)
                    .ok()
                    .flatten()
                    .map(|p| p.primary_repo_path),
            );
        }
    }

    fn attach_runtime_session(
        self: &Arc<Self>,
        bot: &Bot,
        read_only: bool,
        worktree_path: Option<PathBuf>,
        branch: Option<String>,
        primary_repo: Option<PathBuf>,
    ) -> Result<(), (String, String)> {
        let cwd = worktree_path
            .clone()
            .or_else(|| primary_repo.clone())
            .unwrap_or_else(|| self.paths.home().to_path_buf());
        let resolved = self
            .store
            .get_project(&bot.project_id)
            .ok()
            .flatten()
            .and_then(|p| {
                resolve_slot_for_engine(&self.effective_project_tiering(&p), bot.model_slot, bot.engine)
                    .ok()
            });
        let model = resolved.as_ref().map(|r| r.model.clone());
        let effort = resolved.and_then(|r| r.effort);
        let account_source_dir =
            self.resolve_account_source_dir(bot.engine, bot.account_profile.as_deref(), None);
        let (session_id, session, capabilities) =
            self.spawn_pty_with_profile(bot, &cwd, read_only, account_source_dir, model, effort)?;

        let cold_boot_wait = self.cold_boot_wait();
        let rt = BotRuntime::new(
            session_id,
            session,
            bot.engine,
            bot.state,
            read_only,
            capabilities,
            cold_boot_wait,
            branch,
            worktree_path,
            primary_repo,
            self.now_ts(),
        );
        self.sessions.lock().insert(bot.id.clone(), rt);
        self.anti_sleep.acquire();
        Ok(())
    }

    fn cold_boot_wait(&self) -> bool {
        self.pty_backend.requires_boot_readiness() && !self.options.boot_ready_timeout.is_zero()
    }

    fn spawn_pty_with_profile(
        self: &Arc<Self>,
        bot: &Bot,
        cwd: &Path,
        read_only: bool,
        account_source_dir: Option<PathBuf>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<(u64, Arc<dyn PtySession>, CliCapabilities), (String, String)> {
        let shim_dir = self.paths.shim_dir(&bot.id);
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
        let _ = generate_shims(&shim_dir, &exe, &DEFAULT_SHIM_TOOLS);
        let current_path = augmented_user_path();
        let shim_env = build_shim_env(&shim_dir, &current_path);
        let project_safety = self
            .store
            .get_project(&bot.project_id)
            .ok()
            .flatten()
            .map(|p| p.safety_mode);
        let safety_mode = bot
            .safety_mode
            .or(project_safety)
            .unwrap_or_else(|| self.config.lock().default_safety_mode);
        let hot_context = materialize_hot_context_full(
            &self.store,
            &self.prompts,
            &self.paths.profile_dir(&bot.id),
            bot,
        );

        let plan = build_launch_plan(&ProfileSpec {
            paths: self.paths.clone(),
            bot_id: bot.id.clone(),
            project_id: bot.project_id.clone(),
            engine: bot.engine,
            role: bot.role,
            safety_mode,
            bare_profile: bot.bare_profile,
            read_only,
            mcp_enabled: bot.mcp_enabled,
            swarmoo_exe: exe,
            real_path: shim_env.real_path,
            shim_dir: Some(shim_dir),
            account_source_dir,
            worktree_path: cwd.to_path_buf(),
            model,
            effort,
            hot_context: Some(hot_context),
        })
        .map_err(|e| ("adapter_error".into(), e.to_string()))?;

        let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let core_weak = Arc::downgrade(self);
        let bot_id_cb = bot.id.clone();
        let session = self
            .pty_backend
            .spawn(
                PtySpawnOpts {
                    shell: Some(plan.program),
                    args: plan.args,
                    cwd: Some(plan.cwd),
                    env: plan.env,
                    size: PtySize {
                        cols: DEFAULT_COLS,
                        rows: DEFAULT_ROWS,
                        cell_w_px: 8,
                        cell_h_px: 16,
                    },
                },
                Box::new(move |msg| {
                    if let Some(core) = core_weak.upgrade() {
                        core.on_pty_output(&bot_id_cb, session_id, msg);
                    }
                }),
            )
            .map_err(|e| ("pty_error".into(), e.to_string()))?;
        Ok((session_id, Arc::from(session), plan.capabilities))
    }

    fn effective_project_tiering(&self, project: &Project) -> swarmoo_core::ModelTieringConfig {
        let project_override = project
            .config_json
            .get("model_tiering")
            .and_then(|v| serde_json::from_value::<ModelTieringConfig>(v.clone()).ok());
        merge_project_tiering(&self.config.lock().model_tiering, project_override.as_ref())
    }

    fn resolve_account_source_dir(
        &self,
        engine: EngineKind,
        account_profile: Option<&str>,
        explicit_dir: Option<PathBuf>,
    ) -> Option<PathBuf> {
        if explicit_dir.is_some() {
            return explicit_dir;
        }
        let profile = account_profile?;
        let roots = self.probe_env.quota_roots();
        let candidates = match engine {
            EngineKind::Codex => &roots.codex_homes,
            EngineKind::ClaudeCode => &roots.claude_config_dirs,
            _ => return None,
        };
        candidates
            .iter()
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == profile)
            })
            .cloned()
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    pub fn store(&self) -> &SwarmooStore {
        &self.store
    }

    pub fn remote(&self) -> &Arc<RemoteActor> {
        &self.remote
    }

    pub fn remote_bind_addr(&self) -> String {
        self.config.lock().remote.bind_addr.clone()
    }

    pub fn list_live_bots(&self) -> Vec<Bot> {
        let mut bots = self.store.list_bots(None).unwrap_or_default();
        let sessions = self.sessions.lock();
        for bot in &mut bots {
            if let Some(rt) = sessions.get(&bot.id) {
                bot.state = rt.last_state;
            }
        }
        bots
    }

    pub fn list_user_inbox(&self) -> Vec<InboxItem> {
        self.store.list_user_inbox(None, None).unwrap_or_default()
    }

    pub fn send_pty_input(&self, bot_id: &str, bytes: &[u8]) -> Result<(), (String, String)> {
        let res = {
            let g = self.sessions.lock();
            match g.get(bot_id) {
                Some(rt) if rt.session_id != 0 => rt.session.write_all(bytes),
                Some(_) => {
                    return Err((
                        "session_stopped".into(),
                        "Bot session has exited — click Restart to relaunch".into(),
                    ));
                }
                None => {
                    return Err((
                        "session_stopped".into(),
                        "Bot session is not running — click Restart to start".into(),
                    ));
                }
            }
        };
        res.map_err(|e| ("io_error".into(), e.to_string()))
    }

    pub fn resize_pty(&self, bot_id: &str, cols: u16, rows: u16) -> Result<(), (String, String)> {
        let mut g = self.sessions.lock();
        let Some(rt) = g.get_mut(bot_id) else {
            return Ok(());
        };
        if rt.session_id != 0 {
            rt.session
                .resize(cols, rows)
                .map_err(|e| ("io_error".into(), e.to_string()))?;
        }
        rt.terminal.resize(cols, rows);
        Ok(())
    }

    pub async fn resolve_inbox_direct(
        &self,
        item_id: &str,
        approved: bool,
        note: Option<String>,
    ) -> Result<InboxItem, (String, String)> {
        self.resolve_inbox(item_id, approved, note).await
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<IpcEvent> {
        self.event_tx.subscribe()
    }

    pub fn anti_sleep_active(&self) -> bool {
        self.anti_sleep.is_active()
    }

    pub fn shutdown_signal(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn now_utc_ts(&self) -> i64 {
        self.probe_env.now_utc().timestamp()
    }

    fn now_ts(&self) -> i64 {
        self.now_utc_ts()
    }

    pub fn debug_api_config(&self) -> &DebugApiConfig {
        &self.options.debug_api
    }

    pub fn emit_event(&self, event: IpcEvent) {
        {
            let mut log = self.event_log.lock();
            let seq = self.event_seq.fetch_add(1, Ordering::Relaxed) + 1;
            if log.len() >= EVENT_LOG_CAPACITY {
                log.pop_front();
            }
            log.push_back(EventRecord {
                seq,
                event: event.clone(),
            });
        }
        let _ = self.event_tx.send(event);
    }

    pub fn events_since(&self, since: u64, limit: usize) -> (u64, Vec<EventRecord>) {
        let log = self.event_log.lock();
        let latest = log
            .back()
            .map(|r| r.seq)
            .unwrap_or_else(|| self.event_seq.load(Ordering::Relaxed));
        let events = log
            .iter()
            .filter(|r| r.seq > since)
            .take(limit)
            .cloned()
            .collect();
        (latest, events)
    }

    pub fn read_bot_terminal(&self, bot_id: &str, tail: usize) -> Result<BotTerminalView, (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(|e| ("store_error".into(), e.to_string()))?;
        let sessions = self.sessions.lock();
        if let Some(rt) = sessions.get(bot_id) {
            let (cursor_col, cursor_row) = rt.terminal.cursor_pos();
            let (nickname, engine) = match bot {
                Some(ref b) => (b.nickname.clone(), b.engine),
                None => (bot_id.to_string(), EngineKind::ClaudeCode),
            };
            let fetch_lines = tail.saturating_add(rt.terminal.rows() as usize);
            let mut lines = rt.terminal.format_plain_tail(fetch_lines);
            while lines.last().is_some_and(|l| l.is_empty()) && lines.len() > 1 {
                lines.pop();
            }
            if lines.len() > tail {
                let start = lines.len() - tail;
                lines.drain(0..start);
            }
            return Ok(BotTerminalView {
                bot_id: bot_id.to_string(),
                nickname,
                engine,
                state: rt.last_state,
                running: rt.session_id != 0,
                cols: rt.terminal.cols(),
                rows: rt.terminal.rows(),
                cursor_col,
                cursor_row,
                is_alt_screen: rt.terminal.is_alt_screen(),
                scrollback_len: rt.terminal.scrollback_len(),
                screen: rt.terminal.format_plain_active_screen(),
                lines,
                ansi_replay: String::from_utf8_lossy(&rt.terminal.format_vt_replay()).into_owned(),
            });
        }
        drop(sessions);
        let Some(bot) = bot else {
            return Err(("not_found".into(), format!("bot not found: {bot_id}")));
        };
        let status_text = format!(
            "[swarmoo] Bot '{}' ({:?}) is stopped (state: {:?}). Restart to launch its CLI session.",
            bot.nickname, bot.engine, bot.state
        );
        let mut term = Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, 64);
        term.feed(status_text.as_bytes());
        Ok(BotTerminalView {
            bot_id: bot.id,
            nickname: bot.nickname,
            engine: bot.engine,
            state: bot.state,
            running: false,
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
            cursor_col: 0,
            cursor_row: 0,
            is_alt_screen: false,
            scrollback_len: 0,
            screen: status_text.clone(),
            lines: vec![status_text],
            ansi_replay: String::from_utf8_lossy(&term.format_vt_replay()).into_owned(),
        })
    }

    pub fn encode_bot_key(&self, bot_id: &str, key: swarmoo_vt::KeyInput) -> Vec<u8> {
        let mut encoder = swarmoo_vt::KeyEncoder::new();
        if let Some(rt) = self.sessions.lock().get(bot_id) {
            encoder.sync_from_terminal(&rt.terminal);
        }
        encoder.encode(&key)
    }

    pub fn encode_bot_paste(&self, bot_id: &str, text: &str) -> (Vec<u8>, bool) {
        let bracketed = self
            .sessions
            .lock()
            .get(bot_id)
            .is_some_and(|rt| rt.terminal.bracketed_paste_mode());
        (swarmoo_vt::encode_paste_with_mode(text, bracketed), bracketed)
    }

    pub async fn test_custom_llm(&self, prompt: &str) -> Result<String, (String, String)> {
        let cfg = self.config.lock().custom_llm_api.clone();
        let Some(client) = self.summarizer.as_ref() else {
            return Err(("llm_error".into(), "custom LLM client unavailable".into()));
        };
        match client.summarize(cfg.as_ref(), prompt).await {
            Ok(swarmoo_quota::SummarizeOutcome::Summary(reply)) => Ok(reply),
            Ok(swarmoo_quota::SummarizeOutcome::Disabled) => Err((
                "bad_request".into(),
                "custom_llm_api is not configured (base_url empty or unset)".into(),
            )),
            Err(err) => Err(("llm_error".into(), err.to_string())),
        }
    }

    pub fn pty_snapshot_event(&self, bot_id: &str, cols: u16, rows: u16) -> Option<IpcEvent> {
        {
            let mut g = self.sessions.lock();
            if let Some(rt) = g.get_mut(bot_id) {
                if rt.session_id != 0 {
                    let _ = rt.session.resize(cols, rows);
                }
                rt.terminal.resize(cols, rows);
                return Some(IpcEvent::PtySnapshot {
                    bot_id: bot_id.to_string(),
                    cols,
                    rows,
                    vt_replay: rt.terminal.format_vt_replay(),
                });
            }
        }
        // Fallback for stopped/exited bots persisted in SQLite after a daemon restart.
        let bot = self.store.get_bot(bot_id).ok().flatten()?;
        let mut term = Terminal::new(cols.max(20), rows.max(4), 64);
        let msg = format!(
            "\x1b[33m[swarmoo] Bot '{}' ({:?}) is stopped (state: {:?}).\r\nClick Restart to launch its CLI session.\x1b[0m\r\n",
            bot.nickname, bot.engine, bot.state
        );
        term.feed(msg.as_bytes());
        Some(IpcEvent::PtySnapshot {
            bot_id: bot_id.to_string(),
            cols: cols.max(20),
            rows: rows.max(4),
            vt_replay: term.format_vt_replay(),
        })
    }

    pub async fn handle_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        match self.dispatch_request(req).await {
            Ok(resp) => resp,
            Err((code, message)) => IpcResponse::Error { code, message },
        }
    }

    async fn dispatch_request(
        self: &Arc<Self>,
        req: IpcRequest,
    ) -> Result<IpcResponse, (String, String)> {
        match req {
            IpcRequest::Ping => Ok(IpcResponse::ack("pong")),
            IpcRequest::DaemonStop => {
                self.shutdown_signal();
                Ok(IpcResponse::ack("stopping"))
            }
            IpcRequest::SubscribeEvents => Ok(IpcResponse::ack("subscribed")),
            IpcRequest::GetSnapshot => Ok(IpcResponse::Snapshot(self.build_snapshot()?)),
            IpcRequest::ConfigGet => Ok(IpcResponse::Config(self.config.lock().clone())),
            IpcRequest::ConfigUpdate(patch) => {
                let updated = {
                    let mut candidate = self.config.lock().clone();
                    candidate.apply_patch(patch);
                    validate_tiering(&candidate.model_tiering)
                        .map_err(|e| ("tiering_denied".into(), e.to_string()))?;
                    *self.config.lock() = candidate.clone();
                    candidate
                };
                updated
                    .save_to(&self.paths.config_file())
                    .map_err(|e| ("config_error".into(), e.to_string()))?;
                Ok(IpcResponse::Config(updated))
            }
            IpcRequest::ProjectUpsert(spec) => {
                let project = self.upsert_project_and_ensure_admin(spec).await?;
                Ok(IpcResponse::Project(project))
            }
            IpcRequest::ProjectDelete { project_id } => {
                self.delete_project(&project_id).await?;
                Ok(IpcResponse::ack(format!("deleted_project:{project_id}")))
            }
            IpcRequest::BotSpawn(spec) => {
                let bot = self.spawn_bot(spec).await?;
                Ok(IpcResponse::Bot(bot))
            }
            IpcRequest::BotRestart { bot_id } => {
                let bot = self.restart_bot(&bot_id).await?;
                Ok(IpcResponse::Bot(bot))
            }
            IpcRequest::BotTeardown { bot_id } => {
                self.teardown_bot(&bot_id, true).await?;
                Ok(IpcResponse::ack(format!("torn_down:{bot_id}")))
            }
            IpcRequest::BotDelete { bot_id } => {
                self.delete_bot(&bot_id).await?;
                Ok(IpcResponse::ack(format!("deleted_bot:{bot_id}")))
            }
            IpcRequest::BotHookReport { bot_id, state_hint } => {
                self.apply_hook_report(&bot_id, state_hint).await?;
                Ok(IpcResponse::ack(format!("hook:{bot_id}:{state_hint:?}")))
            }
            IpcRequest::PtyAttach { bot_id, cols, rows } => {
                let ev = self
                    .pty_snapshot_event(&bot_id, cols, rows)
                    .ok_or_else(|| ("not_found".into(), format!("no active PTY for {bot_id}")))?;
                self.emit_event(ev);
                Ok(IpcResponse::ack(format!("attached:{bot_id}")))
            }
            IpcRequest::PtyInput { bot_id, bytes } => {
                // Hard interrupt (0x03 Ctrl+C) and interactive keys bypass event_queue immediately.
                self.send_pty_input(&bot_id, &bytes)?;
                Ok(IpcResponse::ack(format!("written:{}", bytes.len())))
            }
            IpcRequest::PtyResize { bot_id, cols, rows } => {
                self.resize_pty(&bot_id, cols, rows)?;
                Ok(IpcResponse::ack(format!("resized:{cols}x{rows}")))
            }
            IpcRequest::ChatPost {
                project_id,
                channel_id,
                sender_id,
                content,
            } => {
                let msg = self
                    .post_chat(&project_id, &channel_id, &sender_id, &content)
                    .await?;
                Ok(IpcResponse::ChatMessage(msg))
            }
            IpcRequest::ChatList {
                project_id,
                channel_id,
                limit,
            } => {
                let msgs = self
                    .store
                    .list_chat_messages(&project_id, &channel_id, limit)
                    .map_err(err_store)?;
                Ok(IpcResponse::ChatMessages(msgs))
            }
            IpcRequest::InboxSend(new_item) => {
                let item = self.send_inbox(new_item).await?;
                Ok(IpcResponse::InboxItem(item))
            }
            IpcRequest::InboxList {
                scope,
                project_id,
                bot_id,
            } => {
                let items = match scope.as_str() {
                    "user" => self
                        .store
                        .list_user_inbox(project_id.as_deref(), None)
                        .map_err(err_store)?,
                    "bot" => {
                        let resolved_bot = bot_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|raw| {
                                self.resolve_bot_target(
                                    project_id.as_deref().unwrap_or(""),
                                    raw,
                                )
                                .map(|b| b.id)
                                .unwrap_or_else(|| raw.to_string())
                            });
                        self.store
                            .list_bot_inbox_filtered(
                                project_id.as_deref(),
                                resolved_bot.as_deref(),
                                None,
                            )
                            .map_err(err_store)?
                    }
                    other => {
                        return Err((
                            "invalid_input".into(),
                            format!("invalid inbox scope: {other}"),
                        ));
                    }
                };
                Ok(IpcResponse::InboxItems(items))
            }
            IpcRequest::InboxResolve {
                item_id,
                approved,
                note,
            } => {
                let resolved = self.resolve_inbox(&item_id, approved, note).await?;
                Ok(IpcResponse::InboxItem(resolved))
            }
            IpcRequest::BbGet { namespace, key } => {
                let entry = self
                    .store
                    .get_blackboard(&namespace, &key)
                    .map_err(err_store)?;
                Ok(IpcResponse::BlackboardEntry(entry))
            }
            IpcRequest::BbList { namespace } => {
                let entries = self
                    .store
                    .list_blackboard(&namespace, None)
                    .map_err(err_store)?;
                Ok(IpcResponse::BlackboardEntries(entries))
            }
            IpcRequest::BbCasSet {
                namespace,
                key,
                expected_version,
                value_json,
                updated_by,
            } => {
                match self
                    .store
                    .cas_set_blackboard(&namespace, &key, expected_version, &value_json, &updated_by)
                    .await
                    .map_err(err_store)?
                {
                    CasResult::Ok(entry) => Ok(IpcResponse::BlackboardEntry(Some(entry))),
                    CasResult::Conflict {
                        current_version,
                        current_value_json,
                    } => Ok(IpcResponse::CasConflict {
                        current_version,
                        current_value_json,
                    }),
                }
            }
            IpcRequest::BbSearch {
                project_id,
                query,
                tier,
                limit,
            } => {
                let hits = match tier.as_deref() {
                    Some("cold") => search_cold(&self.store, &project_id, &query, limit, 240)
                        .map_err(|e| ("memory_error".into(), e.to_string()))?,
                    _ => {
                        let repo = self
                            .store
                            .get_project(&project_id)
                            .map_err(err_store)?
                            .map(|p| p.primary_repo_path)
                            .unwrap_or_else(|| self.paths.home().to_path_buf());
                        search_warm(&self.store, &project_id, &repo, &query, limit)
                            .map_err(|e| ("memory_error".into(), e.to_string()))?
                    }
                };
                Ok(IpcResponse::SearchHits(hits))
            }
            IpcRequest::TaskUpsert(spec) => {
                let task = self.upsert_task(spec).await?;
                Ok(IpcResponse::Task(task))
            }
            IpcRequest::TaskSubmitPow { task_id, pow } => {
                let task = self.submit_task_pow(&task_id, pow).await?;
                Ok(IpcResponse::Task(task))
            }
            IpcRequest::TaskReviewVerdict {
                task_id,
                approved,
                findings,
            } => {
                let task = self
                    .submit_review_verdict(&task_id, approved, &findings)
                    .await?;
                Ok(IpcResponse::Task(task))
            }
            IpcRequest::ShimCheck {
                bot_id,
                program,
                args,
                cwd,
            } => Ok(self.check_shim(&bot_id, &program, &args, &cwd).await?),
            IpcRequest::QuotaProbeNow => {
                let snap = self.probe_quota_now().await;
                Ok(IpcResponse::Quota(snap))
            }
            IpcRequest::SleepytokenTick { project_id } => {
                let res = self.sleepytoken_tick(&project_id).await?;
                Ok(IpcResponse::Sleepytoken(res))
            }
            IpcRequest::PromptList => {
                let list = self
                    .prompts
                    .list()
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Prompts(list))
            }
            IpcRequest::PromptSave { role, content } => {
                let rec = self
                    .prompts
                    .save_override(&role, &content)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Prompt(rec))
            }
            IpcRequest::PromptReset { role } => {
                let rec = self
                    .prompts
                    .reset(&role)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Prompt(rec))
            }
            IpcRequest::PromptExportZip { dest } => {
                let out = self
                    .prompts
                    .export_zip(&dest)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::PathResult { path: out })
            }
            IpcRequest::PromptImportZip { src } => {
                let backup = self
                    .prompts
                    .import_zip(&src)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                let backup_name = backup
                    .file_name()
                    .unwrap_or(backup.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                Ok(IpcResponse::BackupResult {
                    backup: backup_name,
                })
            }
            IpcRequest::PromptRollback { backup_name } => {
                let recs = self
                    .prompts
                    .rollback(&backup_name)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Prompts(recs))
            }
            IpcRequest::TemplateExport { project_id, dest } => {
                let project = self
                    .store
                    .get_project(&project_id)
                    .map_err(err_store)?
                    .ok_or_else(|| ("not_found".into(), format!("project not found: {project_id}")))?;
                let bots = self
                    .store
                    .list_bots(Some(&project_id))
                    .map_err(err_store)?
                    .into_iter()
                    .map(|b| TemplateBotExport {
                        role: b.role,
                        engine: b.engine,
                        model_slot: b.model_slot,
                        safety_mode: b.safety_mode,
                        account_profile: b.account_profile,
                        mcp_enabled: b.mcp_enabled,
                        bare_profile: b.bare_profile,
                        nickname: Some(b.nickname),
                        avatar_id: Some(b.avatar_id),
                    })
                    .collect();
                let custom_prompts = self
                    .prompts
                    .list()
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?
                    .into_iter()
                    .filter(|p| p.is_override)
                    .map(|p| (p.role, p.content))
                    .collect();
                let blackboard_keys = self
                    .store
                    .list_blackboard(&project_namespace(&project_id), None)
                    .map_err(err_store)?
                    .into_iter()
                    .map(|entry| {
                        let val = serde_json::from_str::<Value>(&entry.value_json)
                            .unwrap_or_else(|_| Value::String(entry.value_json));
                        (entry.key, val)
                    })
                    .collect();
                let workspace = WorkspaceConfig::load_from_repo(&project.primary_repo_path)
                    .ok()
                    .flatten()
                    .map(|ws| WorkspaceTemplate {
                        env_files: ws.env_files,
                        readonly_mounts: ws.readonly_mounts,
                        cache_links: ws.cache_links,
                        write_allowlist: ws.write_allowlist,
                    })
                    .unwrap_or_default();
                let source = ProjectExportSource {
                    name: project.name.clone(),
                    safety_mode: project.safety_mode,
                    jrpg_theme: project.jrpg_theme,
                    model_tiering: self.effective_project_tiering(&project),
                    bots,
                    custom_prompts,
                    blackboard_keys,
                    workspace,
                    extra_files: Default::default(),
                };
                let out = export_project_template(&source, &dest)
                    .map_err(|e| ("template_error".into(), e.to_string()))?;
                Ok(IpcResponse::PathResult { path: out })
            }
            IpcRequest::TemplateImport { src, repo_path } => {
                let imported = import_project_template(&src, &repo_path)
                    .map_err(|e| ("template_error".into(), e.to_string()))?;
                let mut spec = imported.project;
                let mut cfg_json = spec.config_json.unwrap_or_else(|| json!({}));
                if let Some(obj) = cfg_json.as_object_mut() {
                    obj.insert(
                        "model_tiering".into(),
                        serde_json::to_value(&imported.template.model_tiering).map_err(err_serde)?,
                    );
                    obj.insert(
                        "template_bots".into(),
                        serde_json::to_value(&imported.bots).map_err(err_serde)?,
                    );
                }
                spec.config_json = Some(cfg_json);
                let project = self.upsert_project_and_ensure_admin(spec).await?;
                for (role, content) in imported.custom_prompts {
                    self.prompts
                        .save_override(&role, &content)
                        .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                }
                let ns = project_namespace(&project.id);
                for (key, value) in imported.blackboard_keys {
                    let _ = self
                        .store
                        .cas_set_blackboard(&ns, &key, 0, &value.to_string(), "template")
                        .await;
                }
                let ws_path = repo_path.join(swarmoo_worktree::WORKSPACE_YAML_FILE);
                let ws_cfg = WorkspaceConfig {
                    env_files: imported.workspace.env_files,
                    readonly_mounts: imported.workspace.readonly_mounts,
                    cache_links: imported.workspace.cache_links,
                    write_allowlist: imported.workspace.write_allowlist,
                };
                if !ws_cfg.is_empty() && !ws_path.exists() {
                    let _ = ws_cfg.save_to_repo(&repo_path);
                }
                Ok(IpcResponse::Project(project))
            }
            IpcRequest::RemoteToggle { enabled, password } => {
                let status = self
                    .remote
                    .toggle(enabled, password, Arc::clone(self))
                    .await
                    .map_err(|e| ("remote_error".into(), e))?;
                Ok(IpcResponse::RemoteStatus(status))
            }
        }
    }

    fn build_snapshot(&self) -> Result<WorkspaceSnapshot, (String, String)> {
        let projects = self.store.list_projects().map_err(err_store)?;
        let mut bots = self.store.list_bots(None).map_err(err_store)?;
        {
            let sessions = self.sessions.lock();
            for bot in &mut bots {
                if let Some(rt) = sessions.get(&bot.id) {
                    bot.state = rt.last_state;
                }
            }
        }
        let tasks = self.store.list_tasks(None).map_err(err_store)?;
        let user_inbox = self.store.list_user_inbox(None, None).map_err(err_store)?;
        let ledger = self.store.ledger_summary(None).map_err(err_store)?;
        let quota = self.last_quota.lock().clone();
        let remote = self.remote.status();
        let config = self.config.lock().clone();
        Ok(WorkspaceSnapshot {
            projects,
            bots,
            tasks,
            user_inbox,
            quota,
            ledger,
            remote,
            config,
        })
    }

    async fn upsert_project_and_ensure_admin(
        self: &Arc<Self>,
        spec: ProjectSpec,
    ) -> Result<Project, (String, String)> {
        let id = spec.id.unwrap_or_else(|| format!("proj-{}", Uuid::new_v4().simple()));
        let project = Project {
            id: id.clone(),
            name: spec.name,
            primary_repo_path: spec.primary_repo_path,
            readonly_repos: spec.readonly_repos,
            safety_mode: spec.safety_mode,
            jrpg_theme: spec.jrpg_theme,
            template_source: spec.template_source,
            config_json: spec.config_json.unwrap_or_else(|| json!({})),
        };
        self.store
            .upsert_project(project.clone())
            .await
            .map_err(err_store)?;

        let existing_admin = self
            .store
            .list_bots(Some(&id))
            .map_err(err_store)?
            .into_iter()
            .any(|b| b.role == BotRole::Admin);
        if !existing_admin {
            let _ = self
                .spawn_bot(BotSpawnSpec {
                    id: Some(format!("admin-{id}")),
                    project_id: id,
                    nickname: Some("Admin".into()),
                    avatar_id: Some("admin".into()),
                    engine: EngineKind::ClaudeCode,
                    role: BotRole::Admin,
                    model_slot: ModelSlot::Planner,
                    safety_mode: None,
                    account_profile: None,
                    mcp_enabled: true,
                    bare_profile: false,
                    worktree_slug: None,
                    branch: None,
                })
                .await?;
        }
        Ok(project)
    }

    pub async fn spawn_bot(self: &Arc<Self>, spec: BotSpawnSpec) -> Result<Bot, (String, String)> {
        self.spawn_bot_inner(spec, None, None).await
    }

    async fn spawn_bot_inner(
        self: &Arc<Self>,
        spec: BotSpawnSpec,
        existing_worktree_path: Option<PathBuf>,
        explicit_account_dir: Option<PathBuf>,
    ) -> Result<Bot, (String, String)> {
        let project = self
            .store
            .get_project(&spec.project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("project not found: {}", spec.project_id)))?;

        let id = spec.id.unwrap_or_else(|| format!("bot-{}", Uuid::new_v4().simple()));
        let locale = self.config.lock().locale;
        let existing_bots = self
            .store
            .list_bots(Some(&project.id))
            .unwrap_or_default();
        let nickname = spec
            .nickname
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| pick_unique_nickname(locale, &existing_bots));
        let bare_profile = spec.bare_profile;
        let read_only = spec.role.is_read_only();
        let tiering = self.effective_project_tiering(&project);
        let resolved = resolve_slot_for_engine(&tiering, spec.model_slot, spec.engine)
            .map_err(|e| ("tiering_denied".into(), e.to_string()))?;
        let model_opt = (!resolved.model.trim().is_empty()).then_some(resolved.model);
        let effort_opt = resolved.effort;

        let effective_slug = spec.worktree_slug.clone().or_else(|| {
            (existing_worktree_path.is_none()
                && spec.role.uses_worktree()
                && has_git_head_commit(&project.primary_repo_path))
            .then(|| {
                let short: String = id
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(24)
                    .collect();
                format!("wt-{short}")
            })
        });
        let (worktree_path, branch) = if let Some(existing_wt) = existing_worktree_path {
            (Some(existing_wt), spec.branch.clone())
        } else if let Some(slug) = effective_slug.as_deref()
            && is_git_repository(&project.primary_repo_path)
        {
            let wt = self
                .worktrees
                .create(&WorktreeCreateOptions {
                    project_id: project.id.clone(),
                    slug: slug.to_string(),
                    primary_repo: project.primary_repo_path.clone(),
                    branch: spec.branch.clone(),
                    base_ref: "HEAD".into(),
                })
                .map_err(|e| ("worktree_error".into(), e.to_string()))?;
            if let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&project.primary_repo_path) {
                let _ = bootstrap_workspace(&project.primary_repo_path, &wt.path, &ws_cfg);
            }
            (Some(wt.path), Some(wt.branch))
        } else {
            (None, spec.branch.clone())
        };

        let cwd = worktree_path
            .clone()
            .unwrap_or_else(|| project.primary_repo_path.clone());
        let bot = Bot {
            id: id.clone(),
            project_id: project.id.clone(),
            nickname,
            avatar_id: spec.avatar_id.unwrap_or_else(|| format!("{:?}", spec.role).to_lowercase()),
            engine: spec.engine,
            role: spec.role,
            model_slot: spec.model_slot,
            safety_mode: spec.safety_mode,
            account_profile: spec.account_profile,
            mcp_enabled: spec.mcp_enabled,
            state: BotState::Idle,
            worktree_path: worktree_path.clone(),
            bare_profile,
        };
        let account_source_dir = self.resolve_account_source_dir(
            bot.engine,
            bot.account_profile.as_deref(),
            explicit_account_dir,
        );
        let (session_id, session, capabilities) =
            self.spawn_pty_with_profile(&bot, &cwd, read_only, account_source_dir, model_opt, effort_opt)?;
        let cold_boot_wait = self.cold_boot_wait();
        let rt = BotRuntime::new(
            session_id,
            session,
            spec.engine,
            BotState::Idle,
            read_only,
            capabilities,
            cold_boot_wait,
            branch,
            worktree_path,
            Some(project.primary_repo_path),
            self.now_ts(),
        );
        // Register runtime BEFORE awaiting SQLite upsert so fast CLI banners are never dropped.
        self.sessions.lock().insert(id.clone(), rt);
        self.anti_sleep.acquire();
        if let Err(err) = self.store.upsert_bot(bot.clone()).await {
            let removed = self.sessions.lock().remove(&id);
            if let Some(mut rt) = removed {
                let _ = rt.session.kill();
                release_inhibition(&mut rt, &self.anti_sleep);
            }
            return Err(err_store(err));
        }
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: id,
            state: BotState::Idle,
        });
        Ok(bot)
    }

    fn persist_bot_state_async(&self, bot_id: &str, state: BotState) {
        if let Some(handle) = &self.rt_handle {
            let store = self.store.clone();
            let id = bot_id.to_string();
            handle.spawn(async move {
                let _ = store.update_bot_state(&id, state).await;
            });
        }
    }

    fn on_pty_output(self: &Arc<Self>, bot_id: &str, session_id: u64, msg: PtyOutputMsg) {
        match msg {
            PtyOutputMsg::Data(bytes) => {
                let (
                    seq,
                    new_state,
                    rate_limited,
                    responses,
                    session_ref,
                    waiting_human_tail,
                    cleared_waiting_human,
                ) = {
                    let mut g = self.sessions.lock();
                    let Some(rt) = g.get_mut(bot_id) else {
                        return;
                    };
                    if rt.session_id != session_id {
                        return;
                    }
                    rt.terminal.feed(&bytes);
                    let responses = rt.terminal.drain_responses();
                    let session_ref = (!responses.is_empty()).then(|| Arc::clone(&rt.session));
                    rt.seq += 1;
                    let titles: Vec<String> = rt
                        .terminal
                        .drain_osc_events()
                        .into_iter()
                        .filter_map(|e| match e {
                            OscEvent::Title(t) => Some(t),
                            _ => None,
                        })
                        .collect();
                    rt.detector
                        .clear_hook_if_idle_manifest(&rt.terminal, &titles);
                    let matched = rt
                        .detector
                        .detect_matched_from_terminal(&rt.terminal, &titles);
                    if !rt.boot_ready {
                        let ready = matches!(
                            matched,
                            Some(BotState::Idle | BotState::WaitingHuman)
                        ) || (!rt.detector.has_idle_rule()
                            && (rt.terminal.bracketed_paste_mode()
                                || !rt.terminal.format_plain_active_screen().trim().is_empty()));
                        if ready {
                            rt.boot_ready = true;
                        }
                    }
                    let detected = matched.unwrap_or(BotState::Idle);
                    let text = String::from_utf8_lossy(&bytes);
                    let limited =
                        self.rate_matcher
                            .hit(&text, swarmoo_quota::ExitStatus::Ok, 0);
                    if limited && rt.pending_handoff_reason.is_none() {
                        rt.pending_handoff_reason = Some("rate limit hit".into());
                    }
                    if let Some(fp) = extract_error_fingerprint(&text) {
                        if rt.last_error_fingerprint.as_deref() == Some(fp.as_str()) {
                            rt.error_streak += 1;
                        } else {
                            rt.last_error_fingerprint = Some(fp);
                            rt.error_streak = 1;
                        }
                        if rt.error_streak >= self.options.breaker_max_errors
                            && rt.pending_breaker_reason.is_none()
                        {
                            rt.pending_breaker_reason = rt.last_error_fingerprint.clone();
                        }
                    }
                    let target_state = if limited {
                        BotState::Sleeping
                    } else {
                        detected
                    };
                    let prev_state = rt.last_state;
                    rt.account_terminal_progress(prev_state, target_state);
                    let changed = if target_state != rt.last_state {
                        rt.last_state = target_state;
                        Some(target_state)
                    } else {
                        None
                    };
                    let (waiting_human_tail, cleared_waiting_human) =
                        match rt.prompt_tracker.observe(target_state, &rt.terminal) {
                            PromptTransition::Opened { screen_tail } => (Some(screen_tail), false),
                            PromptTransition::Cleared => (None, true),
                            PromptTransition::NoChange => (None, false),
                        };
                    rt.last_progress_ts = self.now_ts();
                    (
                        rt.seq,
                        changed,
                        limited,
                        responses,
                        session_ref,
                        waiting_human_tail,
                        cleared_waiting_human,
                    )
                };
                if let Some(session) = session_ref {
                    for reply in responses {
                        let _ = session.write_all(&reply);
                    }
                }
                self.emit_event(IpcEvent::PtyOutput {
                    bot_id: bot_id.to_string(),
                    seq,
                    data: bytes,
                });
                if let Some(state) = new_state {
                    self.persist_bot_state_async(bot_id, state);
                    self.emit_event(IpcEvent::BotStateChanged {
                        bot_id: bot_id.to_string(),
                        state,
                    });
                } else if rate_limited {
                    self.persist_bot_state_async(bot_id, BotState::Sleeping);
                }
                if let Some(screen_tail) = waiting_human_tail
                    && let Some(handle) = &self.rt_handle
                {
                    let core = Arc::clone(self);
                    let id = bot_id.to_string();
                    let now = self.now_ts();
                    handle.spawn(async move {
                        let Ok(Some(bot)) = core.store.get_bot(&id) else {
                            return;
                        };
                        let item = InboxItem {
                            id: format!("inb-{}", Uuid::new_v4().simple()),
                            scope: InboxScope::User,
                            target_bot_id: Some(id.clone()),
                            project_id: Some(bot.project_id),
                            category: InboxCategory::Approval,
                            status: InboxStatus::Pending,
                            payload_json: json!({
                                "bot_id": id,
                                "nickname": bot.nickname,
                                "engine": bot.engine,
                                "kind": "cli_prompt",
                                "screen_tail": screen_tail,
                            })
                            .to_string(),
                            pow_evidence_json: None,
                            priority: PRIORITY_HUMAN,
                            created_at: now,
                        };
                        if core.store.insert_inbox_item(item.clone()).await.is_ok() {
                            core.emit_event(IpcEvent::InboxUpdated {
                                item_id: item.id,
                                scope: "user".into(),
                            });
                        }
                    });
                } else if cleared_waiting_human
                    && let Some(handle) = &self.rt_handle
                {
                    let core = Arc::clone(self);
                    let id = bot_id.to_string();
                    handle.spawn(async move {
                        let Ok(items) = core
                            .store
                            .list_user_inbox(None, Some(InboxStatus::Pending))
                        else {
                            return;
                        };
                        for item in items {
                            if item.category == InboxCategory::Approval
                                && item.target_bot_id.as_deref() == Some(id.as_str())
                                && item.payload_json.contains("\"cli_prompt\"")
                                && core
                                    .store
                                    .resolve_inbox_item(&item.id, InboxStatus::Approved)
                                    .await
                                    .is_ok()
                            {
                                core.emit_event(IpcEvent::InboxUpdated {
                                    item_id: item.id,
                                    scope: "user".into(),
                                });
                            }
                        }
                    });
                }
            }
            PtyOutputMsg::Exited(status) => {
                let is_error = status.code != 0 || status.signal.is_some();
                let next_state = if is_error {
                    BotState::Error
                } else {
                    BotState::Done
                };
                let notice = format!(
                    "\r\n\x1b[33m[swarmoo] Process exited (code={}, signal={:?}) — click Restart to relaunch.\x1b[0m\r\n",
                    status.code, status.signal
                )
                .into_bytes();
                let transitioned = {
                    let mut g = self.sessions.lock();
                    if let Some(rt) = g.get_mut(bot_id)
                        && rt.session_id == session_id
                        && !matches!(rt.last_state, BotState::Error | BotState::Done)
                    {
                        rt.session_id = 0;
                        rt.last_state = next_state;
                        rt.terminal.feed(&notice);
                        rt.seq += 1;
                        release_inhibition(rt, &self.anti_sleep);
                        Some(rt.seq)
                    } else {
                        None
                    }
                };
                if let Some(seq) = transitioned {
                    self.emit_event(IpcEvent::PtyOutput {
                        bot_id: bot_id.to_string(),
                        seq,
                        data: notice,
                    });
                    self.persist_bot_state_async(bot_id, next_state);
                    self.emit_event(IpcEvent::BotStateChanged {
                        bot_id: bot_id.to_string(),
                        state: next_state,
                    });
                }
            }
        }
    }

    pub async fn restart_bot(self: &Arc<Self>, bot_id: &str) -> Result<Bot, (String, String)> {
        let mut bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let old = self.sessions.lock().remove(bot_id);
        if let Some(mut rt) = old {
            let _ = rt.session.kill();
            release_inhibition(&mut rt, &self.anti_sleep);
        }
        bot.state = BotState::Idle;
        let project = self.store.get_project(&bot.project_id).map_err(err_store)?;
        if let Some(wt) = bot.worktree_path.clone()
            && !wt.is_dir()
        {
            if let Some(proj) = project.as_ref()
                && has_git_head_commit(&proj.primary_repo_path)
            {
                let slug = wt
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let short: String = bot
                            .id
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                            .take(24)
                            .collect();
                        format!("wt-{short}")
                    });
                let recreated = self
                    .worktrees
                    .create(&WorktreeCreateOptions {
                        project_id: proj.id.clone(),
                        slug,
                        primary_repo: proj.primary_repo_path.clone(),
                        branch: None,
                        base_ref: "HEAD".into(),
                    })
                    .map_err(|e| ("worktree_error".into(), e.to_string()))?;
                if let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&proj.primary_repo_path) {
                    let _ = bootstrap_workspace(&proj.primary_repo_path, &recreated.path, &ws_cfg);
                }
                bot.worktree_path = Some(recreated.path);
            } else {
                bot.worktree_path = None;
            }
            self.store.upsert_bot(bot.clone()).await.map_err(err_store)?;
        }
        let branch = bot
            .worktree_path
            .as_deref()
            .and_then(detect_worktree_branch);
        self.attach_runtime_session(
            &bot,
            bot.role.is_read_only(),
            bot.worktree_path.clone(),
            branch,
            project.map(|p| p.primary_repo_path),
        )?;
        self.store
            .update_bot_state(bot_id, BotState::Idle)
            .await
            .map_err(err_store)?;
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: bot_id.to_string(),
            state: BotState::Idle,
        });
        if let Some(snap) = self.pty_snapshot_event(bot_id, DEFAULT_COLS, DEFAULT_ROWS) {
            self.emit_event(snap);
        }
        Ok(bot)
    }

    pub async fn delete_bot(&self, bot_id: &str) -> Result<(), (String, String)> {
        self.teardown_bot(bot_id, true).await?;
        let _ = self.store.delete_bot(bot_id).await.map_err(err_store)?;
        Ok(())
    }

    pub async fn delete_project(&self, project_id: &str) -> Result<(), (String, String)> {
        let bots = self
            .store
            .list_bots(Some(project_id))
            .map_err(err_store)?;
        for bot in bots {
            let _ = self.teardown_bot(&bot.id, true).await;
        }
        let _ = self
            .store
            .delete_project(project_id)
            .await
            .map_err(err_store)?;
        Ok(())
    }

    pub async fn teardown_bot(
        &self,
        bot_id: &str,
        remove_worktree: bool,
    ) -> Result<(), (String, String)> {
        let removed = self.sessions.lock().remove(bot_id);
        if let Some(mut rt) = removed {
            let _ = rt.session.kill();
            release_inhibition(&mut rt, &self.anti_sleep);
            if remove_worktree
                && let (Some(repo), Some(wt)) = (rt.primary_repo, rt.worktree_path)
            {
                let _ = self.worktrees.teardown(&repo, &wt, true);
            }
        }
        if self.store.get_bot(bot_id).map_err(err_store)?.is_some() {
            let _ = self.store.update_bot_state(bot_id, BotState::Done).await;
        }
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: bot_id.to_string(),
            state: BotState::Done,
        });
        Ok(())
    }

    async fn apply_hook_report(
        &self,
        bot_id: &str,
        state_hint: BotState,
    ) -> Result<(), (String, String)> {
        if let Some(rt) = self.sessions.lock().get_mut(bot_id) {
            rt.detector.observe_hook(state_hint);
            rt.last_state = state_hint;
            if state_hint == BotState::Idle {
                rt.boot_ready = true;
                rt.delivery_inflight_until = None;
            }
        }
        if self.store.get_bot(bot_id).map_err(err_store)?.is_some() {
            self.store
                .update_bot_state(bot_id, state_hint)
                .await
                .map_err(err_store)?;
        }
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: bot_id.to_string(),
            state: state_hint,
        });
        Ok(())
    }

    async fn post_chat(
        self: &Arc<Self>,
        project_id: &str,
        channel_id: &str,
        sender_id: &str,
        content: &str,
    ) -> Result<ChatMessage, (String, String)> {
        let sender_bot = if sender_id == "human" || sender_id == "daemon" {
            None
        } else {
            self.store.get_bot(sender_id).ok().flatten()
        };
        let (priority, sender_label) = if sender_id == "human" {
            (PRIORITY_HUMAN, "Human".to_string())
        } else if let Some(ref bot) = sender_bot {
            let label = if bot.project_id != project_id {
                format!("{}:{}", bot.project_id, bot.nickname)
            } else {
                bot.nickname.clone()
            };
            (bot.role.priority(), label)
        } else {
            (PRIORITY_WORKER, sender_id.to_string())
        };
        let cross_sender_proj = sender_bot
            .as_ref()
            .filter(|b| b.project_id != project_id)
            .map(|b| b.project_id.clone());

        let msg = ChatMessage {
            id: format!("msg-{}", Uuid::new_v4().simple()),
            project_id: project_id.to_string(),
            channel_id: channel_id.to_string(),
            sender_bot_id: sender_id.to_string(),
            priority,
            content: content.to_string(),
            created_at: self.now_ts(),
        };
        self.store
            .append_chat_message(msg.clone())
            .await
            .map_err(err_store)?;
        self.emit_event(IpcEvent::ChatMessageAdded(msg.clone()));

        let bots = self
            .store
            .list_bots(Some(project_id))
            .map_err(err_store)?;
        let all_projects = self.store.list_projects().unwrap_or_default();
        let all_bots = self.store.list_bots(None).unwrap_or_default();

        if sender_id == "human" {
            let mut local_targets = parse_mentions(content, &bots);
            let mut remote_targets = Vec::new();
            for bot in parse_qualified_mentions(content, &all_projects, &all_bots) {
                if bot.project_id == project_id {
                    if !local_targets.contains(&bot.id) {
                        local_targets.push(bot.id);
                    }
                } else {
                    remote_targets.push(bot);
                }
            }
            if local_targets.is_empty()
                && remote_targets.is_empty()
                && let Some(admin) = bots.iter().find(|b| b.role == BotRole::Admin)
            {
                local_targets.push(admin.id.clone());
            }
            for target_id in &local_targets {
                self.ensure_bot_awake(target_id).await;
                let reply_hint = format_reply_hint(channel_id, self.bot_effective_mcp(target_id));
                let formatted = format!(
                    "[Swarmoo Chat #{channel_id} from {sender_label}]: {content}\n{reply_hint}"
                );
                self.preempted_bots.lock().insert(target_id.clone());
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, target_id),
                        kind: "prompt".into(),
                        target_bot_id: Some(target_id.clone()),
                        priority: PRIORITY_HUMAN,
                        payload_json: json!({ "text": formatted, "channel_id": channel_id })
                            .to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
            for remote_bot in remote_targets {
                if local_targets.contains(&remote_bot.id) {
                    continue;
                }
                self.ensure_bot_awake(&remote_bot.id).await;
                let reply_hint = format_cross_project_chat_reply_hint(
                    project_id,
                    channel_id,
                    None,
                    self.bot_effective_mcp(&remote_bot.id),
                );
                let formatted = format!(
                    "[Cross-Project Chat from {project_id} #{channel_id} by {sender_label}]: {content}\n{reply_hint}"
                );
                self.preempted_bots.lock().insert(remote_bot.id.clone());
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, remote_bot.id),
                        kind: "prompt".into(),
                        target_bot_id: Some(remote_bot.id),
                        priority: PRIORITY_HUMAN,
                        payload_json: json!({ "text": formatted, "channel_id": channel_id })
                            .to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
        } else if sender_id != "daemon" {
            let mut local_targets = parse_mentions(content, &bots);
            let mut remote_targets = Vec::new();
            for bot in parse_qualified_mentions(content, &all_projects, &all_bots) {
                if bot.id == sender_id {
                    continue;
                }
                if bot.project_id == project_id {
                    if !local_targets.contains(&bot.id) {
                        local_targets.push(bot.id);
                    }
                } else {
                    remote_targets.push(bot);
                }
            }
            local_targets.retain(|id| id != sender_id);
            if cross_sender_proj.is_some()
                && local_targets.is_empty()
                && remote_targets.is_empty()
                && let Some(admin) = bots
                    .iter()
                    .find(|b| b.role == BotRole::Admin && b.id != sender_id)
            {
                local_targets.push(admin.id.clone());
            }
            for target_id in &local_targets {
                self.ensure_bot_awake(target_id).await;
                let reply_hint = if let Some(ref src_proj) = cross_sender_proj {
                    format_cross_project_chat_reply_hint(
                        src_proj,
                        channel_id,
                        Some(sender_label.as_str()),
                        self.bot_effective_mcp(target_id),
                    )
                } else {
                    format_reply_hint(channel_id, self.bot_effective_mcp(target_id))
                };
                let formatted = format!(
                    "[Swarmoo Chat #{channel_id} from {sender_label}]: {content}\n{reply_hint}"
                );
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, target_id),
                        kind: "prompt".into(),
                        target_bot_id: Some(target_id.clone()),
                        priority,
                        payload_json: json!({ "text": formatted, "channel_id": channel_id })
                            .to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
            for remote_bot in remote_targets {
                if local_targets.contains(&remote_bot.id) {
                    continue;
                }
                self.ensure_bot_awake(&remote_bot.id).await;
                let reply_target = if sender_label.contains(':') {
                    sender_label.clone()
                } else {
                    format!("{project_id}:{sender_label}")
                };
                let reply_hint = format_cross_project_chat_reply_hint(
                    project_id,
                    channel_id,
                    Some(reply_target.as_str()),
                    self.bot_effective_mcp(&remote_bot.id),
                );
                let formatted = format!(
                    "[Cross-Project Chat from {project_id} #{channel_id} by {sender_label}]: {content}\n{reply_hint}"
                );
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, remote_bot.id),
                        kind: "prompt".into(),
                        target_bot_id: Some(remote_bot.id),
                        priority,
                        payload_json: json!({ "text": formatted, "channel_id": channel_id })
                            .to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
        }
        Ok(msg)
    }

    fn bot_effective_mcp(&self, bot_id: &str) -> bool {
        self.sessions
            .lock()
            .get(bot_id)
            .is_some_and(|rt| rt.capabilities.effective_mcp)
    }

    fn resolve_project_id(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(Some(proj)) = self.store.get_project(trimmed) {
            return Some(proj.id);
        }
        self.store
            .list_projects()
            .ok()?
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(trimmed))
            .map(|p| p.id)
    }

    fn resolve_bot_target(&self, default_project_id: &str, raw_target: &str) -> Option<Bot> {
        let trimmed = raw_target.trim();
        let target = trimmed.strip_prefix('@').unwrap_or(trimmed);
        if target.is_empty() {
            return None;
        }
        if let Ok(Some(bot)) = self.store.get_bot(target) {
            return Some(bot);
        }
        if let Some((proj_ref, bot_ref)) = target.split_once(':').or_else(|| target.split_once('/'))
        {
            let bot_ref = bot_ref.trim();
            if !bot_ref.is_empty()
                && let Some(pid) = self.resolve_project_id(proj_ref)
                && let Ok(bots) = self.store.list_bots(Some(&pid))
            {
                return bots
                    .into_iter()
                    .find(|b| b.id == bot_ref || b.nickname.eq_ignore_ascii_case(bot_ref));
            }
            return None;
        }
        if let Some(pid) = self.resolve_project_id(default_project_id)
            && let Ok(bots) = self.store.list_bots(Some(&pid))
        {
            return bots
                .into_iter()
                .find(|b| b.nickname.eq_ignore_ascii_case(target));
        }
        None
    }

    async fn ensure_bot_awake(self: &Arc<Self>, target_id: &str) {
        // Restart only when the session is absent or dead — never kill a live REPL
        // because screen text matched "error:" or "[done]".
        let needs_restart = self
            .sessions
            .lock()
            .get(target_id)
            .is_none_or(|rt| rt.session_id == 0);
        if needs_restart {
            let _ = self.restart_bot(target_id).await;
        }
    }

    async fn send_inbox(
        self: &Arc<Self>,
        mut new_item: InboxNew,
    ) -> Result<InboxItem, (String, String)> {
        let sender_bot_id = new_item.sender_bot_id.clone();
        let mut target_bot_info: Option<Bot> = None;
        if new_item.scope == InboxScope::Bot {
            let raw_target = new_item
                .target_bot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    (
                        "invalid_input".into(),
                        "scope=bot requires target_bot_id".into(),
                    )
                })?;
            let bot = self
                .resolve_bot_target(new_item.project_id.as_deref().unwrap_or(""), raw_target)
                .ok_or_else(|| {
                    (
                        "not_found".into(),
                        format!("target bot not found: {raw_target}"),
                    )
                })?;
            new_item.target_bot_id = Some(bot.id.clone());
            // Always file Bot Inbox items under the target Bot's canonical project.
            new_item.project_id = Some(bot.project_id.clone());
            target_bot_info = Some(bot);
        }
        let target_role = target_bot_info.as_ref().map(|b| b.role);
        let item = InboxItem {
            id: format!("inb-{}", Uuid::new_v4().simple()),
            scope: new_item.scope,
            target_bot_id: new_item.target_bot_id,
            project_id: new_item.project_id,
            category: new_item.category,
            status: InboxStatus::Pending,
            payload_json: new_item.payload_json,
            pow_evidence_json: new_item.pow_evidence_json,
            priority: new_item.priority,
            created_at: self.now_ts(),
        };
        self.store
            .insert_inbox_item(item.clone())
            .await
            .map_err(err_store)?;
        if item.scope == InboxScope::Bot
            && let Some(target_id) = item.target_bot_id.clone()
        {
            self.ensure_bot_awake(&target_id).await;
            let sender_bot = sender_bot_id
                .as_deref()
                .and_then(|s| self.store.get_bot(s).ok().flatten());
            let cross_sender = sender_bot
                .as_ref()
                .zip(target_bot_info.as_ref())
                .filter(|(sb, tb)| sb.project_id != tb.project_id)
                .map(|(sb, _)| sb);
            let header = if let Some(sb) = cross_sender {
                format!(
                    "[Cross-Project Inbox {:?} id={} from {}:{} ({})]",
                    item.category, item.id, sb.project_id, sb.nickname, sb.id
                )
            } else if let Some(sb) = sender_bot.as_ref() {
                format!("[Inbox {:?} id={} from {}]", item.category, item.id, sb.nickname)
            } else {
                format!("[Inbox {:?} id={}]", item.category, item.id)
            };
            let mut wake_text = match item.pow_evidence_json.as_deref() {
                Some(pow) if !pow.trim().is_empty() => {
                    format!("{header} {} | PoW: {}", item.payload_json, pow)
                }
                _ => format!("{header} {}", item.payload_json),
            };
            if let Some(sb) = cross_sender {
                let reply_addr = format!("{}:{}", sb.project_id, sb.nickname);
                let reply_hint = if self.bot_effective_mcp(&target_id) {
                    format!(
                        "\n(To reply cross-project: call MCP inbox_send with scope=\"bot\", target_bot_id=\"{reply_addr}\", or MCP chat_post with project_id=\"{}\".)",
                        sb.project_id
                    )
                } else {
                    format!(
                        "\n(To reply cross-project: run `swarmoo inbox send --scope bot --target-bot \"{reply_addr}\" --category request --payload '<json>'` or `swarmoo chat post --project \"{}\" --content \"<reply>\"`.)",
                        sb.project_id
                    )
                };
                wake_text.push_str(&reply_hint);
            }
            if item.category == InboxCategory::Deliverable {
                let already_approved = item.payload_json.contains("\"status\":\"approved\"");
                let mcp = self.bot_effective_mcp(&target_id);
                let hint = match (already_approved, mcp) {
                    (true, true) => {
                        "\n(Task is already approved — post the final completion summary in #main via MCP chat_post or: swarmoo msg \"<summary>\")"
                    }
                    (true, false) => {
                        "\n(Task is already approved — post the final completion summary in #main via: swarmoo msg \"<summary>\")"
                    }
                    (false, true) => {
                        "\n(After reviewing and running task review, post the final result in #main via MCP chat_post or: swarmoo msg \"<summary>\")"
                    }
                    (false, false) => {
                        "\n(After reviewing and running task review, post the final result in #main via: swarmoo msg \"<summary>\")"
                    }
                };
                wake_text.push_str(hint);
            } else if item.category == InboxCategory::Request
                && item.payload_json.contains("\"action\":\"review_pow\"")
            {
                let hint = if self.bot_effective_mcp(&target_id) {
                    "\n(Headless Reviewer: audit files and PoW now, then MUST call MCP task_review(task_id, approved, findings) before ending your turn — never wait for TTY confirmation.)"
                } else {
                    "\n(Headless Reviewer: audit files and PoW now, then MUST run `swarmoo task review --task \"<task_id>\" --approve|--reject --findings \"<msg>\"` before ending your turn — never wait for TTY confirmation.)"
                };
                wake_text.push_str(hint);
            } else if item.category == InboxCategory::Request && target_role == Some(BotRole::Worker)
            {
                let hint = if self.bot_effective_mcp(&target_id) {
                    "\n(Headless Worker: terminal stdout is invisible to peers — verify scripts work from any CWD, then if a task_id applies MUST call MCP task_submit_pow (or reply via MCP inbox_send / chat_post) before ending your turn.)"
                } else {
                    "\n(Headless Worker: terminal stdout is invisible to peers — verify scripts work from any CWD, then if a task_id applies MUST run `swarmoo task pow --task \"<task_id>\" --command \"<verify_cmd>\" --exit-code 0 --summary \"<out>\" --diff-stat \"<files>\"` (or reply via `swarmoo inbox send` / `swarmoo msg`) before ending your turn.)"
                };
                wake_text.push_str(hint);
            }
            self.store
                .enqueue_event(EventNew {
                    dedup_key: format!("inbox:{}:{target_id}", item.id),
                    kind: "inbox_wake".into(),
                    target_bot_id: Some(target_id),
                    priority: item.priority,
                    payload_json: json!({
                        "text": wake_text,
                        "inbox_id": item.id,
                    })
                    .to_string(),
                    created_at: item.created_at,
                })
                .await
                .map_err(err_store)?;
        }
        self.emit_event(IpcEvent::InboxUpdated {
            item_id: item.id.clone(),
            scope: format!("{:?}", item.scope).to_lowercase(),
        });
        Ok(item)
    }

    async fn resolve_inbox(
        &self,
        item_id: &str,
        approved: bool,
        _note: Option<String>,
    ) -> Result<InboxItem, (String, String)> {
        let was_pending = matches!(
            self.store.get_inbox_item(item_id).ok().flatten(),
            Some(ref it) if it.status == InboxStatus::Pending
        );
        let status = if approved {
            InboxStatus::Approved
        } else {
            InboxStatus::Rejected
        };
        let resolved = self
            .store
            .resolve_inbox_item(item_id, status)
            .await
            .map_err(err_store)?;
        let had_shim_waiter = if let Some(tx) = self.pending_approvals.lock().remove(item_id) {
            let _ = tx.send(approved);
            true
        } else {
            false
        };
        if !had_shim_waiter && was_pending && resolved.category == InboxCategory::Approval {
            if let Ok(payload) = serde_json::from_str::<Value>(&resolved.payload_json)
                && payload.get("kind").and_then(Value::as_str) == Some("cli_prompt")
                && let Some(bot_id) = payload
                    .get("bot_id")
                    .and_then(Value::as_str)
                    .or(resolved.target_bot_id.as_deref())
            {
                let keystrokes = {
                    let mut g = self.sessions.lock();
                    g.get_mut(bot_id)
                        .filter(|rt| rt.session_id != 0 && rt.last_state == BotState::WaitingHuman)
                        .map(|rt| {
                            let stored = payload
                                .get("screen_tail")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            rt.prompt_tracker.begin_resolve(&rt.terminal, stored, approved)
                        })
                };
                if let Some(bytes) = keystrokes {
                    let _ = self.send_pty_input(bot_id, &bytes);
                }
            }
        }
        self.emit_event(IpcEvent::InboxUpdated {
            item_id: resolved.id.clone(),
            scope: format!("{:?}", resolved.scope).to_lowercase(),
        });
        Ok(resolved)
    }

    /// Runs one Scheduler tick: dispatches queued wake events and executes automatic
    /// session maintenance (circuit breakers, Hot Handoff, and ~60% context rotation).
    pub async fn tick(self: &Arc<Self>, now: i64) {
        let _ = self.dispatch_next_event(now).await;
        self.run_session_maintenance(now).await;
    }

    async fn run_session_maintenance(self: &Arc<Self>, now: i64) {
        let mut breaker_due: Vec<(String, String)> = Vec::new();
        let mut handoff_due: Vec<(String, String)> = Vec::new();
        let mut rotate_due: Vec<String> = Vec::new();

        let snap = self.last_quota.lock().clone();
        let reserve = self.config.lock().reserve_percent;

        {
            let mut g = self.sessions.lock();
            for (bot_id, rt) in g.iter_mut() {
                if matches!(rt.last_state, BotState::Done | BotState::Error) {
                    continue;
                }
                if let Some(reason) = rt.pending_breaker_reason.take() {
                    breaker_due.push((bot_id.clone(), reason));
                    continue;
                }
                if rt.turns >= self.options.breaker_max_turns {
                    breaker_due.push((bot_id.clone(), "max_turns_exceeded".into()));
                    continue;
                }
                let is_actively_working = matches!(
                    rt.last_state,
                    BotState::Thinking
                        | BotState::Coding
                        | BotState::Running
                        | BotState::Reviewing
                        | BotState::Communicating
                );
                if is_actively_working
                    && now - rt.last_progress_ts >= self.options.breaker_stall_secs
                {
                    breaker_due.push((bot_id.clone(), "session_stalled".into()));
                    continue;
                }
                if is_actively_working
                    && !rt.detector.has_idle_rule()
                    && now - rt.last_progress_ts >= 15
                {
                    // Tier-2 manifests lack idle_prompt rules; recover after 15s PTY silence.
                    rt.last_state = BotState::Idle;
                    rt.delivery_inflight_until = None;
                }
                if let Some(reason) = rt.pending_handoff_reason.take() {
                    handoff_due.push((bot_id.clone(), reason));
                    continue;
                }
                if !is_actively_working {
                    if rt.last_state == BotState::Idle {
                        rt.account_active_screen_delta();
                    }
                    if evaluate_rotation(
                        rt.estimated_tokens,
                        self.options.context_budget_tokens,
                        DEFAULT_ROTATION_THRESHOLD,
                        false,
                    )
                    .should_rotate
                    {
                        rotate_due.push(bot_id.clone());
                    }
                }
            }
        }

        for (bot_id, reason) in breaker_due {
            let _ = self.trip_circuit_breaker(&bot_id, &reason, 0).await;
        }

        // Also check quota reserve breach for active Worker bots if not already queued.
        if !snap.windows.is_empty() {
            let active_ids: Vec<String> = self.sessions.lock().keys().cloned().collect();
            for bot_id in active_ids {
                if handoff_due.iter().any(|(id, _)| id == &bot_id) {
                    continue;
                }
                if let Ok(Some(bot)) = self.store.get_bot(&bot_id)
                    && bot.role == BotRole::Worker
                    && !matches!(bot.state, BotState::Done | BotState::Error)
                    && let Some(reason) =
                        needs_handoff(&snap, bot.engine, bot.account_profile.as_deref(), reserve)
                {
                    handoff_due.push((bot_id, reason));
                }
            }
        }

        for (bot_id, reason) in handoff_due {
            let _ = self.perform_hot_handoff_internal(&bot_id, &reason).await;
        }

        for bot_id in rotate_due {
            let _ = self.rotate_session_context(&bot_id).await;
        }
    }

    /// Consumes the next highest-priority dispatchable event from `event_queue`,
    /// enforcing Human soft-preemption and the `WaitingHuman` PTY guard without
    /// churning SQLite writes when queued events target paused or stopped bots.
    pub async fn dispatch_next_event(&self, now: i64) -> Result<Option<String>, (String, String)> {
        let candidates = self
            .store
            .peek_dispatchable_events(now, 32)
            .map_err(err_store)?;
        if candidates.is_empty() {
            return Ok(None);
        }

        for ev in &candidates {
            let Some(target) = ev.target_bot_id.clone() else {
                if self.store.claim_event(&ev.id).await.map_err(err_store)? {
                    self.store.complete_event(&ev.id).await.map_err(err_store)?;
                    return Ok(Some(ev.dedup_key.clone()));
                }
                continue;
            };

            let preempted = self.preempted_bots.lock().contains(&target);
            if preempted && ev.priority < PRIORITY_HUMAN {
                continue;
            }

            let ready = self
                .sessions
                .lock()
                .get(&target)
                .is_some_and(|rt| rt.is_ready_for_delivery(self.options.boot_ready_timeout));
            if !ready {
                continue;
            }

            if !self.store.claim_event(&ev.id).await.map_err(err_store)? {
                continue;
            }

            let payload: Value =
                serde_json::from_str(&ev.payload_json).unwrap_or_else(|_| json!({}));
            let first_text = payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or(&ev.payload_json);
            let mut claimed_ids = vec![ev.id.clone()];
            let mut combined = vec![first_text.to_string()];
            let mut total_chars = first_text.chars().count();
            // Coalesce up to 3 additional queued events for the same target & exact priority
            // so bursty peer chat arrives in one coherent turn without breaking preemption.
            for extra in candidates.iter().filter(|e| {
                e.id != ev.id
                    && e.target_bot_id.as_deref() == Some(target.as_str())
                    && e.priority == ev.priority
            }) {
                if claimed_ids.len() >= 4 {
                    break;
                }
                let ep: Value =
                    serde_json::from_str(&extra.payload_json).unwrap_or_else(|_| json!({}));
                let et = ep
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or(&extra.payload_json);
                let elen = et.chars().count();
                if total_chars + elen > 3000 {
                    break;
                }
                if !self.store.claim_event(&extra.id).await.map_err(err_store)? {
                    continue;
                }
                claimed_ids.push(extra.id.clone());
                combined.push(et.to_string());
                total_chars += elen;
            }
            let raw_text = combined.join("\n\n");
            let needs_prefix = self
                .sessions
                .lock()
                .get(&target)
                .is_some_and(|rt| rt.needs_context_prefix);
            let delivered_text = if needs_prefix {
                let hot_path = self.paths.profile_dir(&target).join("hot_context.md");
                let bot = self.store.get_bot(&target).ok().flatten();
                let role_label = bot
                    .as_ref()
                    .map(|b| format!("{:?}", b.role))
                    .unwrap_or_else(|| "Worker".into());
                let tools_hint = if self.bot_effective_mcp(&target) {
                    "MCP chat_post/bb_*/inbox_*/task_*/bot_* or swarmoo CLI"
                } else {
                    "swarmoo msg/chat/bb/inbox/task/bot"
                };
                format!(
                    "[Swarmoo {role_label} | Context: {} | Tools: {tools_hint}]\n(Headless session rule: read Context file first for role constraints; terminal stdout is invisible to peers — always report deliverables/PoW/replies via {tools_hint} before ending your turn.)\n{raw_text}",
                    hot_path.display()
                )
            } else {
                raw_text
            };

            let grace = if self.pty_backend.requires_boot_readiness() {
                self.options.post_delivery_grace
            } else {
                Duration::ZERO
            };
            match deliver_to_session(
                &self.sessions,
                &target,
                &delivered_text,
                self.options.submit_delay,
                true,
                grace,
            )
            .await
            {
                DeliverOutcome::DeferredWaitingHuman
                | DeliverOutcome::DeferredBusy
                | DeliverOutcome::NoSession => {
                    for cid in claimed_ids {
                        let _ = self.store.requeue_event(&cid).await;
                    }
                    continue;
                }
                DeliverOutcome::Delivered => {
                    if needs_prefix && let Some(rt) = self.sessions.lock().get_mut(&target) {
                        rt.needs_context_prefix = false;
                    }
                    if ev.priority >= PRIORITY_HUMAN {
                        self.preempted_bots.lock().remove(&target);
                    }
                    for cid in claimed_ids {
                        self.store.complete_event(&cid).await.map_err(err_store)?;
                    }
                    return Ok(Some(ev.dedup_key.clone()));
                }
            }
        }
        Ok(None)
    }

    async fn upsert_task(&self, spec: TaskSpec) -> Result<BlackboardTask, (String, String)> {
        let id = spec.id.unwrap_or_else(issue_canonical_task_id);
        let task = BlackboardTask {
            id,
            project_id: spec.project_id,
            swarm_id: spec.swarm_id,
            title: spec.title,
            deps: spec.deps,
            assignee_bot_id: spec.assignee_bot_id,
            reviewer_bot_id: spec.reviewer_bot_id,
            branch: spec.branch,
            status: spec.status.unwrap_or(TaskStatus::Pending),
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
        };
        self.store.upsert_task(task.clone()).await.map_err(err_store)?;
        Ok(task)
    }

    async fn submit_task_pow(
        self: &Arc<Self>,
        task_id: &str,
        pow: PowEvidence,
    ) -> Result<BlackboardTask, (String, String)> {
        if pow.commands.is_empty()
            || pow.diff_stat.trim().is_empty()
            || pow.commands.iter().any(|c| c.exit_code != 0 || c.summary.trim().is_empty())
        {
            return Err((
                "pow_invalid".into(),
                "PoW requires passing commands with exit_code=0, non-empty summary, and diff_stat"
                    .into(),
            ));
        }

        let mut task = self
            .store
            .get_task(task_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
        let project = self
            .store
            .get_project(&task.project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), "project not found".into()))?;

        let mut coder_engine = EngineKind::Codex;
        let mut coder_wt: Option<PathBuf> = None;
        if let Some(assignee) = task.assignee_bot_id.as_deref()
            && let Some(bot) = self.store.get_bot(assignee).map_err(err_store)?
        {
            coder_engine = bot.engine;
            coder_wt = bot.worktree_path.clone();
            if let Some(wt) = bot.worktree_path.as_deref()
                && let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&project.primary_repo_path)
                && !ws_cfg.write_allowlist.is_empty()
            {
                let base_ref = run_git(Some(&project.primary_repo_path), &["rev-parse", "HEAD"])
                    .ok()
                    .and_then(|out| {
                        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        (!s.is_empty()).then_some(s)
                    });
                let report =
                    check_write_allowlist(wt, &ws_cfg.write_allowlist, base_ref.as_deref())
                        .map_err(|e| ("allowlist_error".into(), e.to_string()))?;
                if !report.is_ok() {
                    return Err((
                        "allowlist_violation".into(),
                        format!("modified files outside write_allowlist: {:?}", report.violations),
                    ));
                }
            }
        }

        let pow_json = serde_json::to_string(&pow).map_err(err_serde)?;
        let existing_reviewer = match task.reviewer_bot_id.as_deref() {
            Some(rid) => self
                .store
                .get_bot(rid)
                .map_err(err_store)?
                .filter(|b| b.project_id == task.project_id),
            None => {
                let busy_reviewers: HashSet<String> = self
                    .store
                    .list_tasks(Some(&task.project_id))
                    .map_err(err_store)?
                    .into_iter()
                    .filter(|t| t.id != task.id && t.status == TaskStatus::ReadyForReview)
                    .filter_map(|t| t.reviewer_bot_id)
                    .collect();
                self.store
                    .list_bots(Some(&task.project_id))
                    .map_err(err_store)?
                    .into_iter()
                    .find(|b| {
                        b.role == BotRole::Reviewer
                            && b.engine != coder_engine
                            && !busy_reviewers.contains(&b.id)
                    })
            }
        };
        let reviewer_id = if let Some(mut rev) = existing_reviewer {
            if rev.worktree_path != coder_wt {
                rev.worktree_path = coder_wt.clone();
                self.store.upsert_bot(rev.clone()).await.map_err(err_store)?;
                let needs_restart = self
                    .sessions
                    .lock()
                    .get(&rev.id)
                    .is_some_and(|rt| rt.session_id != 0 && rt.worktree_path != coder_wt);
                if needs_restart {
                    let _ = self.restart_bot(&rev.id).await;
                }
            }
            rev.id
        } else {
            let reviewer_engine = pick_heterogeneous_engine(coder_engine);
            let reviewer = self
                .spawn_bot_inner(
                    BotSpawnSpec {
                        id: None,
                        project_id: task.project_id.clone(),
                        nickname: Some("Reviewer".into()),
                        avatar_id: Some("reviewer".into()),
                        engine: reviewer_engine,
                        role: BotRole::Reviewer,
                        model_slot: ModelSlot::Reviewer,
                        safety_mode: None,
                        account_profile: None,
                        mcp_enabled: true,
                        bare_profile: true,
                        worktree_slug: None,
                        branch: task.branch.clone(),
                    },
                    coder_wt.clone(),
                    None,
                )
                .await?;
            reviewer.id
        };

        task.status = TaskStatus::ReadyForReview;
        task.pow_status = Some("verified".into());
        task.pow_evidence_json = Some(pow_json.clone());
        task.reviewer_bot_id = Some(reviewer_id.clone());
        self.store.upsert_task(task.clone()).await.map_err(err_store)?;
        let _ = self
            .send_inbox(InboxNew {
                scope: InboxScope::Bot,
                target_bot_id: Some(reviewer_id),
                project_id: Some(task.project_id.clone()),
                sender_bot_id: None,
                category: InboxCategory::Request,
                payload_json: json!({
                    "task_id": task.id,
                    "title": task.title,
                    "branch": task.branch,
                    "worktree_path": coder_wt,
                    "action": "review_pow",
                })
                .to_string(),
                pow_evidence_json: Some(pow_json),
                priority: PRIORITY_ADMIN,
            })
            .await;
        Ok(task)
    }

    async fn submit_review_verdict(
        self: &Arc<Self>,
        task_id: &str,
        approved: bool,
        findings: &str,
    ) -> Result<BlackboardTask, (String, String)> {
        let mut task = self
            .store
            .get_task(task_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;
        if task.status == TaskStatus::Done {
            return if approved {
                Ok(task)
            } else {
                Err(("conflict".into(), format!("task {task_id} is already done")))
            };
        }

        if approved {
            let project = self.store.get_project(&task.project_id).map_err(err_store)?;
            let worker_bot = match task.assignee_bot_id.as_deref() {
                Some(wid) => self.store.get_bot(wid).map_err(err_store)?,
                None => None,
            };
            let reviewer_bot = match task.reviewer_bot_id.as_deref() {
                Some(rid) => self.store.get_bot(rid).map_err(err_store)?,
                None => None,
            };
            if let Some(proj) = project.as_ref()
                && is_git_repository(&proj.primary_repo_path)
            {
                let worker_rt_branch = task.assignee_bot_id.as_deref().and_then(|wid| {
                    self.sessions
                        .lock()
                        .get(wid)
                        .and_then(|rt| rt.branch.clone())
                });
                let worker_wt_branch = worker_bot
                    .as_ref()
                    .and_then(|b| b.worktree_path.as_deref())
                    .and_then(detect_worktree_branch);
                let merge_branch = task
                    .branch
                    .clone()
                    .or(worker_rt_branch)
                    .or(worker_wt_branch);
                if let Some(branch) = merge_branch {
                    let msg = format!("Merge task {}: {}", task.id, task.title);
                    if let Err(err) = self
                        .worktrees
                        .merge_branch(&proj.primary_repo_path, &branch, &msg)
                    {
                        return match err {
                            swarmoo_worktree::WorktreeError::MergeConflict(detail) => {
                                Err(("merge_conflict".into(), detail))
                            }
                            other => Err(("worktree_error".into(), other.to_string())),
                        };
                    }
                }
            }

            task.status = TaskStatus::Done;
            self.store.upsert_task(task.clone()).await.map_err(err_store)?;
            let _ = self
                .send_inbox(InboxNew {
                    scope: InboxScope::User,
                    target_bot_id: None,
                    project_id: Some(task.project_id.clone()),
                    sender_bot_id: None,
                    category: InboxCategory::Deliverable,
                    payload_json: json!({ "task_id": task.id, "title": task.title }).to_string(),
                    pow_evidence_json: task.pow_evidence_json.clone(),
                    priority: PRIORITY_ADMIN,
                })
                .await;
            if let Ok(bots) = self.store.list_bots(Some(&task.project_id))
                && let Some(admin) = bots.into_iter().find(|b| {
                    b.role == BotRole::Admin
                        && Some(b.id.as_str()) != task.reviewer_bot_id.as_deref()
                })
            {
                let _ = self
                    .send_inbox(InboxNew {
                        scope: InboxScope::Bot,
                        target_bot_id: Some(admin.id),
                        project_id: Some(task.project_id.clone()),
                        sender_bot_id: None,
                        category: InboxCategory::Deliverable,
                        payload_json: json!({
                            "task_id": task.id,
                            "title": task.title,
                            "status": "approved",
                            "findings": findings,
                        })
                        .to_string(),
                        pow_evidence_json: task.pow_evidence_json.clone(),
                        priority: PRIORITY_ADMIN,
                    })
                    .await;
            }
            if let Some(worker) = worker_bot.as_ref()
                && worker.role == BotRole::Worker
            {
                let _ = self.teardown_bot(&worker.id, true).await;
            }
            if let Some(rev) = reviewer_bot.as_ref()
                && rev.role == BotRole::Reviewer
            {
                let _ = self.teardown_bot(&rev.id, false).await;
            }
            return Ok(task);
        }

        if !has_file_line_evidence(findings) {
            return Err((
                "review_evidence_missing".into(),
                "blocking review findings must cite file:line evidence".into(),
            ));
        }

        if task.review_rounds < 1 {
            task.review_rounds += 1;
            task.status = TaskStatus::Rework;
            self.store.upsert_task(task.clone()).await.map_err(err_store)?;
            let _ = self
                .send_inbox(InboxNew {
                    scope: InboxScope::Bot,
                    target_bot_id: task.assignee_bot_id.clone(),
                    project_id: Some(task.project_id.clone()),
                    sender_bot_id: None,
                    category: InboxCategory::Request,
                    payload_json: json!({ "task_id": task.id, "findings": findings }).to_string(),
                    pow_evidence_json: None,
                    priority: PRIORITY_ADMIN,
                })
                .await;
        } else {
            task.review_rounds += 1;
            task.status = TaskStatus::Escalated;
            self.store.upsert_task(task.clone()).await.map_err(err_store)?;
            let _ = self
                .send_inbox(InboxNew {
                    scope: InboxScope::User,
                    target_bot_id: None,
                    project_id: Some(task.project_id.clone()),
                    sender_bot_id: None,
                    category: InboxCategory::Blocker,
                    payload_json: json!({
                        "task_id": task.id,
                        "reason": "max rework rounds exceeded",
                        "findings": findings,
                    })
                    .to_string(),
                    pow_evidence_json: task.pow_evidence_json.clone(),
                    priority: PRIORITY_HUMAN,
                })
                .await;
        }
        Ok(task)
    }

    async fn trip_circuit_breaker(
        self: &Arc<Self>,
        bot_id: &str,
        reason: &str,
        duration_ms: u64,
    ) -> Result<(), (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;

        let to_kill = {
            let mut g = self.sessions.lock();
            g.get_mut(bot_id).map(|rt| {
                rt.session_id = 0;
                rt.last_state = BotState::Error;
                release_inhibition(rt, &self.anti_sleep);
                Arc::clone(&rt.session)
            })
        };
        if let Some(session) = to_kill {
            let _ = session.kill();
        }
        self.store
            .update_bot_state(bot_id, BotState::Error)
            .await
            .map_err(err_store)?;
        let _ = self
            .store
            .cas_set_blackboard(
                &bot_namespace(&bot.id),
                "breaker_snapshot",
                0,
                &json!({ "reason": reason, "ts": self.now_ts() }).to_string(),
                "daemon",
            )
            .await;
        self.store
            .record_cost(CostLedgerEntry {
                id: format!("cost-{}", Uuid::new_v4().simple()),
                project_id: bot.project_id.clone(),
                bot_id: bot.id.clone(),
                role: bot.role,
                engine: bot.engine,
                model_slot: bot.model_slot,
                duration_ms,
                turns: 1,
                est_usage_json: "{}".into(),
                reason: format!("breaker:{reason}"),
                created_at: self.now_ts(),
            })
            .await
            .map_err(err_store)?;
        let _ = self
            .send_inbox(InboxNew {
                scope: InboxScope::User,
                target_bot_id: None,
                project_id: Some(bot.project_id),
                sender_bot_id: None,
                category: InboxCategory::Blocker,
                payload_json: json!({ "bot_id": bot.id, "reason": reason }).to_string(),
                pow_evidence_json: None,
                priority: PRIORITY_HUMAN,
            })
            .await;
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: bot_id.to_string(),
            state: BotState::Error,
        });
        Ok(())
    }

    async fn check_shim(
        self: &Arc<Self>,
        bot_id: &str,
        program: &str,
        args: &[String],
        cwd: &Path,
    ) -> Result<IpcResponse, (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let project = self
            .store
            .get_project(&bot.project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), "project not found".into()))?;

        let read_only = self
            .sessions
            .lock()
            .get(bot_id)
            .map(|rt| rt.read_only)
            .unwrap_or(bot.role.is_read_only());
        let mode = if read_only {
            PolicyMode::ReadOnly
        } else {
            PolicyMode::from(bot.safety_mode.unwrap_or(project.safety_mode))
        };
        let ws_cfg = WorkspaceConfig::load_from_repo(&project.primary_repo_path)
            .ok()
            .flatten()
            .unwrap_or_default();
        let wt_root = bot
            .worktree_path
            .clone()
            .unwrap_or_else(|| project.primary_repo_path.clone());

        let verdict = evaluate_command(
            &CommandContext {
                mode,
                worktree_root: &wt_root,
                cwd,
                primary_branch: Some("main"),
                write_allowlist: &ws_cfg.write_allowlist,
            },
            program,
            args,
        );
        match verdict {
            CommandVerdict::Allow { extra_args, reason } => Ok(IpcResponse::ShimVerdict {
                allow: true,
                extra_args,
                reason,
            }),
            CommandVerdict::Deny { reason } => Ok(IpcResponse::ShimVerdict {
                allow: false,
                extra_args: vec![],
                reason: Some(reason),
            }),
            CommandVerdict::ApprovalRequired { reason } => {
                let (tx, rx) = oneshot::channel();
                let item = self
                    .send_inbox(InboxNew {
                        scope: InboxScope::User,
                        target_bot_id: Some(bot_id.to_string()),
                        project_id: Some(project.id),
                        sender_bot_id: None,
                        category: InboxCategory::Approval,
                        payload_json: json!({
                            "bot_id": bot_id,
                            "program": program,
                            "args": args,
                            "reason": reason,
                        })
                        .to_string(),
                        pow_evidence_json: None,
                        priority: PRIORITY_HUMAN,
                    })
                    .await?;
                self.pending_approvals.lock().insert(item.id, tx);
                let approved = rx.await.unwrap_or(false);
                let extra_args = if approved && program == "git" {
                    swarmoo_worktree::SAFE_GIT_ARGS
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                } else {
                    vec![]
                };
                Ok(IpcResponse::ShimVerdict {
                    allow: approved,
                    extra_args,
                    reason: Some(reason),
                })
            }
        }
    }

    pub async fn probe_quota_now(&self) -> QuotaSnapshot {
        let cfg = self.config.lock().clone();
        let snap = probe_all(&*self.probe_env, &cfg);
        *self.last_quota.lock() = snap.clone();
        let _ = self
            .reset_scheduler
            .lock()
            .evaluate(&*self.probe_env, &cfg.reset_card_hooks, &snap);
        snap
    }

    async fn perform_hot_handoff_internal(
        self: &Arc<Self>,
        bot_id: &str,
        reason: &str,
    ) -> Result<String, (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let snap = self.last_quota.lock().clone();
        let reserve = self.config.lock().reserve_percent;
        let candidates =
            discover_handoff_candidates(&*self.probe_env, bot.engine, bot.account_profile.as_deref());
        let branch = self
            .sessions
            .lock()
            .get(bot_id)
            .and_then(|rt| rt.branch.clone())
            .or_else(|| bot.worktree_path.as_deref().and_then(detect_worktree_branch))
            .unwrap_or_else(|| "HEAD".into());

        let decision = select_handoff(HandoffRequest {
            current_engine: bot.engine,
            current_profile: bot.account_profile.as_deref(),
            candidates: &candidates,
            snapshot: &snap,
            reserve_percent: reserve,
            slot: bot.model_slot,
            branch: &branch,
            reason,
        })
        .map_err(|e| ("handoff_error".into(), e.to_string()))?;

        // Checkpoint commit inside the bot's isolated Worktree using safe git flags.
        let wt_path = bot.worktree_path.clone();
        if let Some(wt) = wt_path.as_deref() {
            let _ = safe_git_command(Some(wt)).args(["add", "-A"]).output();
            let _ = safe_git_command(Some(wt))
                .args(["commit", "-m", "chore: hot-handoff checkpoint"])
                .output();
        }

        let base_handoff_md = build_handoff_md(&HandoffInput {
            task_id: Some(bot.id.clone()),
            goals: vec![format!("Continue branch {branch}")],
            verified_progress: vec![reason.to_string()],
            pow_evidence: None,
            remaining_work: vec![decision.instructions.clone()],
            key_paths: wt_path
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        });
        let api_cfg = self.config.lock().custom_llm_api.clone();
        let handoff_md =
            maybe_summarize_handoff(self.summarizer.as_ref(), api_cfg.as_ref(), base_handoff_md)
                .await;

        self.teardown_bot(bot_id, false).await?;

        // Spawn replacement onto the exact same Worktree path & branch BEFORE launching PTY.
        let next_bot = self
            .spawn_bot_inner(
                BotSpawnSpec {
                    id: None,
                    project_id: bot.project_id.clone(),
                    nickname: Some(format!("{}-ho", bot.nickname)),
                    avatar_id: Some(bot.avatar_id.clone()),
                    engine: decision.target_engine,
                    role: bot.role,
                    model_slot: bot.model_slot,
                    safety_mode: bot.safety_mode,
                    account_profile: decision.target_profile,
                    mcp_enabled: bot.mcp_enabled,
                    bare_profile: bot.bare_profile,
                    worktree_slug: None,
                    branch: Some(branch.clone()),
                },
                wt_path,
                decision.target_config_dir,
            )
            .await?;

        let handoff_ready = self
            .sessions
            .lock()
            .get_mut(&next_bot.id)
            .map(|rt| {
                rt.branch = Some(branch);
                rt.is_boot_ready(self.options.boot_ready_timeout)
            })
            .unwrap_or(false);
        let handoff_text = format!("handoff.md\n{handoff_md}");
        if handoff_ready {
            let _ = deliver_to_session(
                &self.sessions,
                &next_bot.id,
                &handoff_text,
                self.options.submit_delay,
                false,
                Duration::ZERO,
            )
            .await;
        } else {
            let _ = self
                .store
                .enqueue_event(EventNew {
                    dedup_key: format!("handoff:{}:{}", next_bot.id, self.now_ts()),
                    kind: "prompt".into(),
                    target_bot_id: Some(next_bot.id.clone()),
                    priority: PRIORITY_ADMIN,
                    payload_json: json!({ "text": handoff_text }).to_string(),
                    created_at: self.now_ts(),
                })
                .await;
        }
        Ok(next_bot.id)
    }

    async fn sleepytoken_tick(
        self: &Arc<Self>,
        project_id: &str,
    ) -> Result<SleepytokenTickResult, (String, String)> {
        const ALL_ENGINES: &[EngineKind] = &[
            EngineKind::ClaudeCode,
            EngineKind::Codex,
            EngineKind::Agy,
            EngineKind::OpenCode,
            EngineKind::Pi,
            EngineKind::DshTui,
        ];
        let cfg = self.config.lock().sleepytoken.clone();
        if !cfg.enabled {
            return Ok(SleepytokenTickResult {
                ran: false,
                reason: Some("disabled".into()),
                bot_id: None,
                branch: None,
                candidate_text: None,
            });
        }
        let project = self
            .store
            .get_project(project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("project not found: {project_id}")))?;
        let sessions_dir = self.paths.logs_dir();
        let candidates = collect_candidates(
            &*self.probe_env,
            &SleepytokenContext {
                project_id,
                repo_path: &project.primary_repo_path,
                swarmoo_sessions_dir: Some(sessions_dir.as_path()),
                enabled_engines: ALL_ENGINES,
                config: &cfg,
            },
        );
        let snap = self.last_quota.lock().clone();
        let Some(decision) = evaluate_trigger(
            &cfg,
            &snap,
            self.probe_env.now_utc(),
            ALL_ENGINES,
            &candidates,
        ) else {
            return Ok(SleepytokenTickResult {
                ran: false,
                reason: Some("gate_not_met".into()),
                bot_id: None,
                branch: None,
                candidate_text: None,
            });
        };

        let slug = swarmoo_worktree::branch_to_path_slug(&decision.branch);
        let worker = self
            .spawn_bot(BotSpawnSpec {
                id: None,
                project_id: project.id.clone(),
                nickname: Some("Sleepytoken".into()),
                avatar_id: Some("sleepy".into()),
                engine: decision.engine,
                role: BotRole::Worker,
                model_slot: ModelSlot::Coder,
                safety_mode: Some(SafetyMode::Tiered),
                account_profile: decision.account_profile,
                mcp_enabled: false,
                bare_profile: true,
                worktree_slug: Some(slug),
                branch: Some(decision.branch.clone()),
            })
            .await?;

        let _ = self
            .send_inbox(InboxNew {
                scope: InboxScope::User,
                target_bot_id: None,
                project_id: Some(project.id),
                sender_bot_id: None,
                category: InboxCategory::Deliverable,
                payload_json: json!({
                    "bot_id": worker.id,
                    "branch": decision.branch,
                    "idea": decision.candidate.text,
                })
                .to_string(),
                pow_evidence_json: None,
                priority: PRIORITY_WORKER,
            })
            .await;

        Ok(SleepytokenTickResult {
            ran: true,
            reason: None,
            bot_id: Some(worker.id),
            branch: Some(decision.branch),
            candidate_text: Some(decision.candidate.text),
        })
    }

    async fn rotate_session_context(
        self: &Arc<Self>,
        bot_id: &str,
    ) -> Result<bool, (String, String)> {
        let used_tokens = self
            .sessions
            .lock()
            .get(bot_id)
            .map(|rt| rt.estimated_tokens)
            .unwrap_or(0);
        let decision = evaluate_rotation(
            used_tokens,
            self.options.context_budget_tokens,
            DEFAULT_ROTATION_THRESHOLD,
            false,
        );
        if !decision.should_rotate {
            return Ok(false);
        }
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let hot = materialize_hot_context_for_bot(
            &self.store,
            &self.prompts,
            &self.paths.profile_dir(&bot.id),
            &bot,
        );
        let base_handoff_md = build_handoff_md(&HandoffInput {
            task_id: Some(bot.id.clone()),
            goals: vec!["Resume after context rotation".into()],
            verified_progress: vec![format!("usage_ratio={:.2}", decision.usage_ratio)],
            pow_evidence: None,
            remaining_work: vec!["Continue pending task".into()],
            key_paths: bot
                .worktree_path
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        });
        let api_cfg = self.config.lock().custom_llm_api.clone();
        let handoff_md =
            maybe_summarize_handoff(self.summarizer.as_ref(), api_cfg.as_ref(), base_handoff_md)
                .await;

        let project = self.store.get_project(&bot.project_id).ok().flatten();
        let Some((old_session, wt, read_only)) = ({
            let mut g = self.sessions.lock();
            g.get_mut(bot_id).and_then(|rt| {
                if matches!(rt.last_state, BotState::Done | BotState::Error) {
                    return None;
                }
                rt.session_id = 0;
                release_inhibition(rt, &self.anti_sleep);
                Some((
                    Arc::clone(&rt.session),
                    rt.worktree_path
                        .clone()
                        .or_else(|| project.as_ref().map(|p| p.primary_repo_path.clone())),
                    rt.read_only,
                ))
            })
        }) else {
            return Ok(false);
        };
        let _ = old_session.kill();
        drop(old_session);

        let cwd = wt.unwrap_or_else(|| self.paths.home().to_path_buf());
        let resolved = project.as_ref().and_then(|p| {
            resolve_slot_for_engine(&self.effective_project_tiering(p), bot.model_slot, bot.engine)
                .ok()
        });
        let model = resolved.as_ref().map(|r| r.model.clone());
        let effort = resolved.and_then(|r| r.effort);
        let account_source_dir =
            self.resolve_account_source_dir(bot.engine, bot.account_profile.as_deref(), None);
        let (fresh_session_id, fresh, capabilities) =
            self.spawn_pty_with_profile(&bot, &cwd, read_only, account_source_dir, model, effort)?;
        let mut fresh_opt = Some(fresh);
        let cold_boot_wait = self.cold_boot_wait();
        let rotated = {
            let mut g = self.sessions.lock();
            g.get_mut(bot_id).and_then(|rt| {
                if matches!(rt.last_state, BotState::Done | BotState::Error) {
                    return None;
                }
                let fresh = fresh_opt.take().expect("fresh session");
                Some(reset_runtime_after_rotation(
                    rt,
                    &bot,
                    fresh_session_id,
                    fresh,
                    capabilities,
                    cold_boot_wait,
                    self.now_ts(),
                    &self.anti_sleep,
                ))
            })
        };
        let Some((displaced_session, ev)) = rotated else {
            if let Some(unused_fresh) = fresh_opt {
                let _ = unused_fresh.kill();
                drop(unused_fresh);
            }
            return Ok(false);
        };
        drop(displaced_session);
        self.emit_event(ev);
        self.persist_bot_state_async(bot_id, BotState::Idle);
        self.emit_event(IpcEvent::BotStateChanged {
            bot_id: bot_id.to_string(),
            state: BotState::Idle,
        });
        let rotation_text = format!("{hot}\n\n{handoff_md}");
        let boot_ready = self
            .sessions
            .lock()
            .get(bot_id)
            .is_some_and(|rt| rt.is_boot_ready(self.options.boot_ready_timeout));
        if boot_ready {
            let _ = deliver_to_session(
                &self.sessions,
                bot_id,
                &rotation_text,
                self.options.submit_delay,
                false,
                Duration::ZERO,
            )
            .await;
        } else {
            let _ = self
                .store
                .enqueue_event(EventNew {
                    dedup_key: format!("rotate:{bot_id}:{fresh_session_id}"),
                    kind: "prompt".into(),
                    target_bot_id: Some(bot_id.to_string()),
                    priority: PRIORITY_ADMIN,
                    payload_json: json!({ "text": rotation_text }).to_string(),
                    created_at: self.now_ts(),
                })
                .await;
        }
        Ok(true)
    }

    pub fn pending_events_count(&self, project_id: &str) -> usize {
        self.store
            .list_tasks(Some(project_id))
            .map(|t| {
                t.into_iter()
                    .filter(|x| x.status != TaskStatus::Done)
                    .count()
            })
            .unwrap_or(0)
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.remote.shutdown().await;
        let ids: Vec<String> = self.sessions.lock().keys().cloned().collect();
        for id in ids {
            let removed = self.sessions.lock().remove(&id);
            if let Some(mut rt) = removed {
                let _ = rt.session.kill();
                release_inhibition(&mut rt, &self.anti_sleep);
            }
        }
        let _ = self.store.flush().await;
        let _ = fs::remove_file(self.paths.pid_file());
    }
}

fn augmented_user_path() -> OsString {
    static CACHED: OnceLock<OsString> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let mut dirs: Vec<PathBuf> = Vec::new();
            let mut seen: HashSet<PathBuf> = HashSet::new();
            let mut push = |p: PathBuf| {
                if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
                    dirs.push(p);
                }
            };

            if let Some(cur) = std::env::var_os("PATH") {
                for p in std::env::split_paths(&cur) {
                    push(p);
                }
            }

            if let Some(home) = dirs::home_dir() {
                for rel in [
                    ".local/bin",
                    ".cargo/bin",
                    "bin",
                    ".npm-global/bin",
                    ".bun/bin",
                    ".volta/bin",
                    ".mise/shims",
                ] {
                    let p = home.join(rel);
                    if p.is_dir() {
                        push(p);
                    }
                }
            }

            #[cfg(unix)]
            {
                for sys in ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"] {
                    let p = PathBuf::from(sys);
                    if p.is_dir() {
                        push(p);
                    }
                }
            }

            std::env::join_paths(dirs)
                .unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin")))
        })
        .clone()
}

fn is_git_repository(path: &Path) -> bool {
    path.is_dir() && path.ancestors().any(|dir| dir.join(".git").exists())
}

fn has_git_head_commit(path: &Path) -> bool {
    is_git_repository(path)
        && safe_git_command(Some(path))
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .is_ok_and(|o| o.status.success())
}

fn pick_unique_nickname(locale: swarmoo_core::Locale, existing: &[Bot]) -> String {
    let pool = i18n::nickname_pool(locale);
    let used: HashSet<String> = existing
        .iter()
        .map(|b| b.nickname.to_ascii_lowercase())
        .collect();
    for &name in pool {
        if !used.contains(&name.to_ascii_lowercase()) {
            return name.to_string();
        }
    }
    let base = pool[existing.len() % pool.len()];
    for n in 2..=99 {
        let candidate = format!("{base}-{n}");
        if !used.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{base}-{}", existing.len() + 1)
}

fn engine_mention_aliases(engine: EngineKind) -> &'static [&'static str] {
    match engine {
        EngineKind::ClaudeCode => &["claude", "claudecode", "claude_code"],
        EngineKind::Codex => &["codex"],
        EngineKind::Agy => &["agy", "antigravity"],
        EngineKind::OpenCode => &["opencode"],
        EngineKind::Pi => &["pi"],
        EngineKind::DshTui => &["dsh", "dsh-tui"],
    }
}

fn format_reply_hint(channel_id: &str, effective_mcp: bool) -> String {
    if effective_mcp {
        if channel_id == "main" {
            "(To reply in Project Chat, call MCP chat_post or run: swarmoo msg \"<your reply>\")".to_string()
        } else {
            format!(
                "(To reply in #{channel_id}, call MCP chat_post with channel_id=\"{channel_id}\" or run: swarmoo chat post --channel \"{channel_id}\" --content \"<your reply>\")"
            )
        }
    } else if channel_id == "main" {
        "(To reply in Project Chat, run: swarmoo msg \"<your reply>\")".to_string()
    } else {
        format!(
            "(To reply in #{channel_id}, run: swarmoo chat post --channel \"{channel_id}\" --content \"<your reply>\")"
        )
    }
}

fn format_cross_project_chat_reply_hint(
    target_project_id: &str,
    channel_id: &str,
    reply_bot_addr: Option<&str>,
    mcp_enabled: bool,
) -> String {
    let mention_prefix = reply_bot_addr
        .and_then(|addr| addr.split_once(':').map(|(_, nick)| nick).or(Some(addr)))
        .map(|nick| format!("@{nick} "))
        .unwrap_or_default();
    if mcp_enabled {
        if let Some(addr) = reply_bot_addr {
            format!(
                "(To reply cross-project: call MCP chat_post with project_id=\"{target_project_id}\", channel_id=\"{channel_id}\", content=\"{mention_prefix}<reply>\", or MCP inbox_send with scope=\"bot\", target_bot_id=\"{addr}\".)"
            )
        } else {
            format!(
                "(To reply cross-project: call MCP chat_post with project_id=\"{target_project_id}\", channel_id=\"{channel_id}\".)"
            )
        }
    } else if let Some(addr) = reply_bot_addr {
        format!(
            "(To reply cross-project: run `swarmoo chat post --project \"{target_project_id}\" --channel \"{channel_id}\" --content \"{mention_prefix}<reply>\"` or `swarmoo inbox send --scope bot --target-bot \"{addr}\" --category request --payload '<json>'`.)"
        )
    } else {
        format!(
            "(To reply cross-project: run `swarmoo chat post --project \"{target_project_id}\" --channel \"{channel_id}\" --content \"<reply>\"`.)"
        )
    }
}

fn mention_boundary_allows_prefix(content: &str, at_idx: usize) -> bool {
    let prev = content[..at_idx].chars().next_back();
    !prev.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn mention_matches_at(after_at: &str, pat: &str) -> bool {
    after_at.is_char_boundary(pat.len())
        && after_at[..pat.len()].eq_ignore_ascii_case(pat)
        && after_at[pat.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
}

fn parse_qualified_mentions(
    content: &str,
    projects: &[Project],
    all_bots: &[Bot],
) -> Vec<Bot> {
    if projects.is_empty() || all_bots.is_empty() || !content.contains('@') {
        return Vec::new();
    }
    let mut candidates: Vec<(String, &Bot)> = Vec::new();
    for proj in projects {
        let mut proj_refs = vec![proj.id.as_str()];
        if !proj.name.is_empty()
            && !proj.name.contains(char::is_whitespace)
            && !proj.name.eq_ignore_ascii_case(&proj.id)
        {
            proj_refs.push(proj.name.as_str());
        }
        for bot in all_bots.iter().filter(|b| b.project_id == proj.id) {
            let mut bot_refs = vec![bot.id.as_str()];
            if !bot.nickname.is_empty() && !bot.nickname.eq_ignore_ascii_case(&bot.id) {
                bot_refs.push(bot.nickname.as_str());
            }
            for pref in &proj_refs {
                for bref in &bot_refs {
                    for sep in [':', '/'] {
                        candidates.push((format!("{pref}{sep}{bref}"), bot));
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut out: Vec<Bot> = Vec::new();
    for (at_idx, _) in content.match_indices('@') {
        if !mention_boundary_allows_prefix(content, at_idx) {
            continue;
        }
        let after_at = &content[at_idx + 1..];
        let Some((_, bot)) = candidates
            .iter()
            .find(|(pat, _)| mention_matches_at(after_at, pat))
        else {
            continue;
        };
        if !out.iter().any(|existing| existing.id == bot.id) {
            out.push((*bot).clone());
        }
    }
    out
}

fn parse_mentions(content: &str, bots: &[Bot]) -> Vec<String> {
    if bots.is_empty() || !content.contains('@') {
        return Vec::new();
    }
    let all_ids: Vec<&str> = bots.iter().map(|b| b.id.as_str()).collect();
    let mut candidates: Vec<(String, Vec<&str>, u8)> = Vec::with_capacity(bots.len() * 3 + 3);
    for pat in ["everyone", "所有人", "all"] {
        candidates.push((pat.to_string(), all_ids.clone(), 0));
    }
    for bot in bots {
        candidates.push((bot.id.clone(), vec![bot.id.as_str()], 1));
        if !bot.nickname.is_empty() {
            candidates.push((bot.nickname.clone(), vec![bot.id.as_str()], 1));
        }
    }
    let mut alias_groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for bot in bots {
        for alias in engine_mention_aliases(bot.engine) {
            if let Some((_, ids)) = alias_groups
                .iter_mut()
                .find(|(a, _)| a.eq_ignore_ascii_case(alias))
            {
                if !ids.contains(&bot.id.as_str()) {
                    ids.push(bot.id.as_str());
                }
            } else {
                alias_groups.push((alias, vec![bot.id.as_str()]));
            }
        }
    }
    for (alias, ids) in alias_groups {
        candidates.push((alias.to_string(), ids, 2));
    }
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.2.cmp(&b.2)));

    let mut out = Vec::new();
    for (at_idx, _) in content.match_indices('@') {
        if !mention_boundary_allows_prefix(content, at_idx) {
            continue;
        }
        let after_at = &content[at_idx + 1..];
        let Some((_, targets, _)) = candidates
            .iter()
            .find(|(pat, _, _)| mention_matches_at(after_at, pat))
        else {
            continue;
        };
        for id in targets {
            if !out.iter().any(|existing| existing == id) {
                out.push((*id).to_string());
            }
        }
    }
    out
}

fn pick_heterogeneous_engine(coder: EngineKind) -> EngineKind {
    match coder {
        EngineKind::ClaudeCode => EngineKind::Codex,
        EngineKind::Codex => EngineKind::ClaudeCode,
        EngineKind::Agy => EngineKind::ClaudeCode,
        _ => EngineKind::ClaudeCode,
    }
}

fn has_file_line_evidence(findings: &str) -> bool {
    findings.split_whitespace().any(|tok| {
        let Some((file, line)) = tok.split_once(':') else {
            return false;
        };
        !file.is_empty() && line.chars().next().is_some_and(|c| c.is_ascii_digit())
    })
}

fn err_store(e: swarmoo_store::StoreError) -> (String, String) {
    ("store_error".into(), e.to_string())
}

fn err_serde(e: serde_json::Error) -> (String, String) {
    ("serde_error".into(), e.to_string())
}

#[allow(dead_code)]
fn _keep_event_status_used(_: EventStatus) {}

#[cfg(test)]
mod mention_tests {
    use super::*;

    fn mk_bot(id: &str, nickname: &str, engine: EngineKind) -> Bot {
        Bot {
            id: id.into(),
            project_id: "p1".into(),
            nickname: nickname.into(),
            avatar_id: "worker".into(),
            engine,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: None,
            mcp_enabled: true,
            state: BotState::Idle,
            worktree_path: None,
            bare_profile: true,
        }
    }

    #[test]
    fn parse_mentions_handles_cjk_punctuation_longest_match_and_email_boundaries() {
        let bots = vec![
            mk_bot("b-cody", "Cody", EngineKind::Codex),
            mk_bot("b-cody2", "Cody-2", EngineKind::Codex),
            mk_bot("b-p3", "p3-worker", EngineKind::Agy),
            mk_bot("b-zh1", "大超", EngineKind::ClaudeCode),
            mk_bot("b-zh2", "小美", EngineKind::ClaudeCode),
        ];

        assert_eq!(
            parse_mentions("请 @Cody、@p3-worker 各在 #main", &bots),
            vec!["b-cody", "b-p3"]
        );
        assert_eq!(
            parse_mentions("- @Cody：写\n- @p3-worker：等", &bots),
            vec!["b-cody", "b-p3"]
        );
        assert_eq!(
            parse_mentions("请@Cody和@p3-worker讨论", &bots),
            vec!["b-cody", "b-p3"]
        );
        assert_eq!(
            parse_mentions("@所有人请注意", &bots),
            vec!["b-cody", "b-cody2", "b-p3", "b-zh1", "b-zh2"]
        );
        assert_eq!(parse_mentions("@大超、@小美", &bots), vec!["b-zh1", "b-zh2"]);
        assert_eq!(parse_mentions("dev@codex.io", &bots), Vec::<String>::new());
        assert_eq!(parse_mentions("@Cod", &bots), Vec::<String>::new());
        assert_eq!(parse_mentions("@Cody2", &bots), Vec::<String>::new());
        assert_eq!(parse_mentions("@Cody-2", &bots), vec!["b-cody2"]);

        let projects = vec![
            Project {
                id: "proj-a".into(),
                name: "Alpha".into(),
                primary_repo_path: "/tmp/a".into(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: swarmoo_core::JrpgTheme::Office,
                template_source: None,
                config_json: "{}".into(),
            },
            Project {
                id: "proj-b".into(),
                name: "tmp-test".into(),
                primary_repo_path: "/tmp/b".into(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: swarmoo_core::JrpgTheme::Office,
                template_source: None,
                config_json: "{}".into(),
            },
            Project {
                id: "proj-c".into(),
                name: "Gamma".into(),
                primary_repo_path: "/tmp/c".into(),
                readonly_repos: vec![],
                safety_mode: SafetyMode::Tiered,
                jrpg_theme: swarmoo_core::JrpgTheme::Office,
                template_source: None,
                config_json: "{}".into(),
            },
        ];
        let mut all_bots = vec![
            mk_bot("b-local-admin", "Admin", EngineKind::ClaudeCode),
            mk_bot("b-remote-cody", "Cody", EngineKind::Codex),
            mk_bot("b-remote-p3", "p3-worker", EngineKind::Agy),
        ];
        all_bots[0].project_id = "proj-c".into();
        all_bots[1].project_id = "proj-a".into();
        all_bots[2].project_id = "proj-b".into();
        let matched: Vec<String> = parse_qualified_mentions(
            "@proj-c:Admin、@proj-a:Cody、@tmp-test:p3-worker：请汇报 https://x@y:80",
            &projects,
            &all_bots,
        )
        .into_iter()
        .map(|b| b.id)
        .collect();
        assert_eq!(matched, vec!["b-local-admin", "b-remote-cody", "b-remote-p3"]);
    }
}
