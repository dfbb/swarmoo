use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use swarmoo_capabilities::CapabilityLibrary;
use swarmoo_cli_adapter::SUBMIT_DELAY;
use swarmoo_core::{
    Bot, Config, InboxItem, IpcEvent, IpcRequest, IpcResponse, ModelTieringConfig,
    Project, QuotaSnapshot, SwarmooPaths, TaskStatus, WorkerRunStatus, WorkspaceSnapshot,
};
use swarmoo_memory::{search_cold, search_warm};
use swarmoo_quota::{
    CustomSummarizerClient, OsProbeEnv, ProbeEnv, RateLimitMatcher, ResetHookScheduler,
    merge_project_tiering, probe_all, validate_tiering,
};
use swarmoo_store::{CasResult, SwarmooStore};
use swarmoo_tunnel::{DefaultTunnelBackend, TunnelBackend};
use swarmoo_worktree::WorktreeManager;
use tokio::sync::{Notify, broadcast, oneshot, watch};

pub use crate::bot_hub::BotTerminalView;
use crate::bot_hub::{self, release_bot_sessions_on_shutdown};
use crate::bot_session::BotRuntime;
use crate::collab;
use crate::debug_api::DebugApiConfig;
use crate::orchestrator::auth::{CallerPrincipal, WorkerTokenRegistry, authorize_request};
use crate::pty_backend::{NativePtyBackend, PtyBackend};
use crate::ratchet::{NativeRatchetRunner, RatchetExecutor, RatchetRunner};
use crate::remote::RemoteActor;
use crate::scheduler::{self, CliInventoryProbe, OsCliProbe, Scheduler};
use crate::service::AntiSleepController;
use crate::worker_runner::{NativeWorkerBackend, WorkerBackend};

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const EVENT_LOG_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventRecord {
    pub seq: u64,
    pub event: IpcEvent,
}

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub submit_delay: Duration,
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
    pub worker_backend: Arc<dyn WorkerBackend>,
    pub ratchet_runner: Arc<dyn RatchetRunner>,
    pub cli_probe: Arc<dyn CliInventoryProbe>,
    pub probe_env: Arc<dyn ProbeEnv>,
    pub tunnel_backend: Arc<dyn TunnelBackend>,
    pub remote_bind_addr: Option<String>,
    pub options: DaemonOptions,
}

impl Default for DaemonDeps {
    fn default() -> Self {
        let default_logs_dir = SwarmooPaths::resolve()
            .map(|p| p.worker_logs_dir())
            .unwrap_or_else(|_| PathBuf::from(".swarmoo/logs/workers"));
        Self {
            pty_backend: Arc::new(NativePtyBackend),
            worker_backend: Arc::new(NativeWorkerBackend::new(default_logs_dir)),
            ratchet_runner: Arc::new(NativeRatchetRunner),
            cli_probe: Arc::new(OsCliProbe),
            probe_env: Arc::new(OsProbeEnv),
            tunnel_backend: Arc::new(DefaultTunnelBackend),
            remote_bind_addr: None,
            options: DaemonOptions::default(),
        }
    }
}

pub struct DaemonCore {
    pub(crate) paths: SwarmooPaths,
    pub(crate) store: SwarmooStore,
    pub(crate) worktrees: WorktreeManager,
    pub(crate) capabilities: CapabilityLibrary,
    pub(crate) pty_backend: Arc<dyn PtyBackend>,
    pub(crate) worker_backend: Arc<dyn WorkerBackend>,
    pub(crate) ratchet_executor: RatchetExecutor,
    pub(crate) cli_probe: Arc<dyn CliInventoryProbe>,
    pub(crate) probe_env: Arc<dyn ProbeEnv>,
    pub(crate) remote: Arc<RemoteActor>,
    pub(crate) summarizer: Option<CustomSummarizerClient>,
    pub(crate) options: DaemonOptions,
    pub(crate) rt_handle: Option<tokio::runtime::Handle>,
    pub(crate) config: Mutex<Config>,
    pub(crate) last_quota: Mutex<QuotaSnapshot>,
    pub(crate) reset_scheduler: Mutex<ResetHookScheduler>,
    pub(crate) next_session_id: AtomicU64,
    pub(crate) sessions: Mutex<HashMap<String, BotRuntime>>,
    pub(crate) pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    pub(crate) preempted_bots: Mutex<HashSet<String>>,
    pub(crate) rate_matcher: RateLimitMatcher,
    pub(crate) anti_sleep: AntiSleepController,
    pub(crate) scheduler: Scheduler,
    pub(crate) scheduler_notify: Arc<Notify>,
    pub(crate) worker_tokens: WorkerTokenRegistry,
    pub(crate) orchestration: crate::orchestrator::OrchestrationState,
    dispatch_orch_first: AtomicBool,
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
        let now = deps.probe_env.now_utc().timestamp();
        let _recovered = store.reconcile_crashed_runs_and_leases(now).await?;
        let _recovered_events = store.recover_processing_events().await?;
        let _ = fs::write(paths.pid_file(), std::process::id().to_string());

        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let worktrees = WorktreeManager::new(paths.clone());
        let capabilities = CapabilityLibrary::new(paths.clone());
        let ratchet_executor =
            RatchetExecutor::new(deps.ratchet_runner, paths.home().to_path_buf());
        let enable_os_inhibit = deps.options.enable_os_inhibit;
        let remote = Arc::new(RemoteActor::with_backend(
            deps.remote_bind_addr,
            deps.tunnel_backend,
        ));
        crate::orchestrator::reconcile_on_boot(&store, &worktrees, &paths, now).await?;
        let scheduler = Scheduler::new();
        if let Ok(leases) = store.list_scope_leases(None) {
            scheduler.hydrate_leases(leases);
        }

        let core = Arc::new(Self {
            paths,
            store,
            worktrees,
            capabilities,
            pty_backend: deps.pty_backend,
            worker_backend: deps.worker_backend,
            ratchet_executor,
            cli_probe: deps.cli_probe,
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
            scheduler,
            scheduler_notify: Arc::new(Notify::new()),
            worker_tokens: WorkerTokenRegistry::new(),
            orchestration: crate::orchestrator::OrchestrationState::new(),
            dispatch_orch_first: AtomicBool::new(false),
            event_seq: AtomicU64::new(0),
            event_log: Mutex::new(VecDeque::with_capacity(EVENT_LOG_CAPACITY)),
            event_tx,
            shutdown_tx,
        });
        bot_hub::restore_active_sessions(&core).await;
        Ok(core)
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    pub fn store(&self) -> &SwarmooStore {
        &self.store
    }

    pub fn capabilities(&self) -> &CapabilityLibrary {
        &self.capabilities
    }

    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    pub fn worker_tokens(&self) -> &WorkerTokenRegistry {
        &self.worker_tokens
    }

    pub fn scheduler_notify(&self) -> &Arc<Notify> {
        &self.scheduler_notify
    }

    pub fn notify_scheduler(&self) {
        self.scheduler_notify.notify_one();
    }

    pub fn maintenance_interval(&self) -> Duration {
        let secs = self.config.lock().scheduler.maintenance_interval_secs.max(1);
        Duration::from_secs(secs)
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

    pub(crate) fn effective_project_tiering(&self, project: &Project) -> ModelTieringConfig {
        let project_override = project
            .config_json
            .get("model_tiering")
            .and_then(|v| serde_json::from_value::<ModelTieringConfig>(v.clone()).ok());
        merge_project_tiering(&self.config.lock().model_tiering, project_override.as_ref())
    }

    pub fn send_pty_input(&self, bot_id: &str, bytes: &[u8]) -> Result<(), (String, String)> {
        bot_hub::send_pty_input(self, bot_id, bytes)
    }

    pub fn resize_pty(&self, bot_id: &str, cols: u16, rows: u16) -> Result<(), (String, String)> {
        bot_hub::resize_pty(self, bot_id, cols, rows)
    }

    pub fn read_bot_terminal(&self, bot_id: &str, tail: usize) -> Result<BotTerminalView, (String, String)> {
        bot_hub::read_bot_terminal(self, bot_id, tail)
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

    pub fn pty_snapshot_event(&self, bot_id: &str, cols: u16, rows: u16) -> Option<IpcEvent> {
        bot_hub::pty_snapshot_event(self, bot_id, cols, rows)
    }

    pub fn worker_snapshot_event(&self, run_id: &str) -> Option<IpcEvent> {
        self.scheduler.worker_snapshot_event(run_id)
    }

    pub async fn resolve_inbox_direct(
        self: &Arc<Self>,
        item_id: &str,
        approved: bool,
        note: Option<String>,
    ) -> Result<InboxItem, (String, String)> {
        collab::resolve_inbox(self, item_id, approved, note).await
    }

    pub async fn dispatch_next_event(&self, now: i64) -> Result<Option<String>, (String, String)> {
        collab::dispatch_next_event(self, now).await
    }

    pub async fn dispatch_scheduler(self: &Arc<Self>, now: i64) {
        let _ = collab::dispatch_next_event(self, now).await;
        if self.dispatch_orch_first.fetch_xor(true, Ordering::AcqRel) {
            crate::orchestrator::dispatch_tick(self, now).await;
            scheduler::dispatch_ready(self, now).await;
        } else {
            scheduler::dispatch_ready(self, now).await;
            crate::orchestrator::dispatch_tick(self, now).await;
        }
    }

    pub async fn maintenance_tick(self: &Arc<Self>, now: i64) {
        bot_hub::run_session_maintenance(self, now).await;
        crate::orchestrator::stall_monitor_tick(self, now).await;
        if self.dispatch_orch_first.fetch_xor(true, Ordering::AcqRel) {
            crate::orchestrator::dispatch_tick(self, now).await;
            scheduler::dispatch_ready(self, now).await;
        } else {
            scheduler::dispatch_ready(self, now).await;
            crate::orchestrator::dispatch_tick(self, now).await;
        }
    }

    pub async fn tick(self: &Arc<Self>, now: i64) {
        self.dispatch_scheduler(now).await;
        bot_hub::run_session_maintenance(self, now).await;
    }

    pub async fn probe_quota_now(&self) -> QuotaSnapshot {
        let cfg = self.config.lock().clone();
        let snap = probe_all(&*self.probe_env, &cfg);
        *self.last_quota.lock() = snap.clone();
        let _ = self
            .reset_scheduler
            .lock()
            .evaluate(&*self.probe_env, &cfg.reset_card_hooks, &snap);
        self.notify_scheduler();
        snap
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

    pub fn pending_events_count(&self, project_id: &str) -> usize {
        self.store
            .list_tasks(Some(project_id))
            .map(|t| t.into_iter().filter(|x| x.status != TaskStatus::Done).count())
            .unwrap_or(0)
    }

    fn build_snapshot(&self) -> Result<WorkspaceSnapshot, (String, String)> {
        let projects = self.store.list_projects().map_err(err_store)?;
        let bots = self.list_live_bots();
        let tasks = self.store.list_tasks(None).map_err(err_store)?;
        let user_inbox = self.store.list_user_inbox(None, None).map_err(err_store)?;
        let active_runs = self
            .store
            .list_worker_runs(None, None, Some(WorkerRunStatus::Running), None)
            .map_err(err_store)?;
        let scope_leases = self.scheduler.list_leases(None);
        let orchestrations = self
            .store
            .list_orchestration_run_summaries(None, None, None)
            .unwrap_or_default();
        let quota = self.last_quota.lock().clone();
        let remote = self.remote.status();
        let config = self.config.lock().clone();
        let ledger = self.store.ledger_summary(None).map_err(err_store)?;
        Ok(WorkspaceSnapshot {
            projects,
            bots,
            tasks,
            user_inbox,
            active_runs,
            scope_leases,
            orchestrations,
            quota,
            ledger,
            remote,
            config,
        })
    }

    pub async fn handle_request(self: &Arc<Self>, req: IpcRequest) -> IpcResponse {
        self.handle_request_with_token(req, None).await
    }

    pub async fn handle_request_with_token(
        self: &Arc<Self>,
        req: IpcRequest,
        worker_token: Option<&str>,
    ) -> IpcResponse {
        let principal = match self.worker_tokens.resolve(worker_token) {
            Ok(p) => p,
            Err((code, message)) => return IpcResponse::Error { code, message },
        };
        if let Err((code, message)) = authorize_request(self, &principal, &req) {
            return IpcResponse::Error { code, message };
        }
        let emits_workspace_change = matches!(
            &req,
            IpcRequest::ProjectUpsert(_)
                | IpcRequest::ProjectBatchUpsert(_)
                | IpcRequest::ProjectDelete { .. }
                | IpcRequest::BotSpawn(_)
                | IpcRequest::BotRestart { .. }
                | IpcRequest::BotTeardown { .. }
                | IpcRequest::BotDelete { .. }
                | IpcRequest::CapabilitySave { .. }
                | IpcRequest::CapabilityDeleteOverride { .. }
                | IpcRequest::CapabilityRollback { .. }
                | IpcRequest::SkillImportDir { .. }
                | IpcRequest::SkillSetScriptTrust { .. }
                | IpcRequest::CapabilityBindingUpsert(_)
                | IpcRequest::CapabilityBindingDelete { .. }
                | IpcRequest::TaskDelete { .. }
                | IpcRequest::TemplateImport { .. }
        );
        match Box::pin(self.dispatch_request(req, &principal)).await {
            Ok(resp) => {
                if emits_workspace_change && resp.is_ok() {
                    self.emit_event(IpcEvent::WorkspaceChanged);
                }
                resp
            }
            Err((code, message)) => IpcResponse::Error { code, message },
        }
    }

    async fn dispatch_request(
        self: &Arc<Self>,
        req: IpcRequest,
        principal: &CallerPrincipal,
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
            IpcRequest::ProjectList => Ok(IpcResponse::Projects(
                self.store.list_projects().map_err(err_store)?,
            )),
            IpcRequest::ProjectUpsert(spec) => {
                Ok(IpcResponse::Project(bot_hub::upsert_project(self, spec).await?))
            }
            IpcRequest::ProjectBatchUpsert(specs) => {
                let mut created = Vec::with_capacity(specs.len());
                for spec in specs {
                    created.push(bot_hub::upsert_project(self, spec).await?);
                }
                Ok(IpcResponse::Projects(created))
            }
            IpcRequest::ProjectDelete { project_id } => {
                bot_hub::delete_project(self, &project_id).await?;
                Ok(IpcResponse::ack(format!("deleted_project:{project_id}")))
            }
            IpcRequest::BotList { project_id } => {
                let resolved_pid = project_id
                    .as_deref()
                    .and_then(|p| collab::resolve_project_id(self, p));
                let filter = if project_id.is_some() && resolved_pid.is_none() {
                    project_id.as_deref()
                } else {
                    resolved_pid.as_deref()
                };
                let mut bots = self.store.list_bots(filter).map_err(err_store)?;
                let sessions = self.sessions.lock();
                for b in &mut bots {
                    if let Some(rt) = sessions.get(&b.id) {
                        b.state = rt.last_state;
                    }
                }
                Ok(IpcResponse::Bots(bots))
            }
            IpcRequest::BotSpawn(spec) => Ok(IpcResponse::Bot(bot_hub::spawn_bot(self, spec).await?)),
            IpcRequest::BotRestart { bot_id } => {
                Ok(IpcResponse::Bot(bot_hub::restart_bot(self, &bot_id).await?))
            }
            IpcRequest::BotTeardown { bot_id } => {
                bot_hub::teardown_bot(self, &bot_id, true).await?;
                Ok(IpcResponse::ack(format!("torn_down:{bot_id}")))
            }
            IpcRequest::BotDelete { bot_id } => {
                bot_hub::delete_bot(self, &bot_id).await?;
                Ok(IpcResponse::ack(format!("deleted_bot:{bot_id}")))
            }
            IpcRequest::BotHookReport { bot_id, state_hint } => {
                bot_hub::apply_hook_report(self, &bot_id, state_hint).await?;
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
            } => Ok(IpcResponse::ChatMessage(
                collab::post_chat(self, &project_id, &channel_id, &sender_id, &content).await?,
            )),
            IpcRequest::ChatList {
                project_id,
                channel_id,
                limit,
            } => Ok(IpcResponse::ChatMessages(
                self.store
                    .list_chat_messages(&project_id, &channel_id, limit)
                    .map_err(err_store)?,
            )),
            IpcRequest::InboxSend(new_item) => Ok(IpcResponse::InboxItem(
                collab::send_inbox(self, new_item).await?,
            )),
            IpcRequest::InboxList {
                scope,
                project_id,
                bot_id,
                status,
                limit,
            } => {
                let mut items = match scope.as_str() {
                    "user" => self
                        .store
                        .list_user_inbox(project_id.as_deref(), status)
                        .map_err(err_store)?,
                    "bot" => {
                        let resolved_bot = bot_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|raw| {
                                collab::resolve_bot_target(
                                    self,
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
                                status,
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
                if let Some(max) = limit {
                    items.truncate(max);
                }
                Ok(IpcResponse::InboxItems(items))
            }
            IpcRequest::InboxResolve {
                item_id,
                approved,
                note,
            } => Ok(IpcResponse::InboxItem(
                collab::resolve_inbox(self, &item_id, approved, note).await?,
            )),
            IpcRequest::InboxReopen { item_id } => Ok(IpcResponse::InboxItem(
                collab::reopen_inbox(self, &item_id).await?,
            )),
            IpcRequest::BbGet { namespace, key } => Ok(IpcResponse::BlackboardEntry(
                self.store.get_blackboard(&namespace, &key).map_err(err_store)?,
            )),
            IpcRequest::BbList { namespace } => Ok(IpcResponse::BlackboardEntries(
                self.store
                    .list_blackboard(&namespace, None)
                    .map_err(err_store)?,
            )),
            IpcRequest::BbCasSet {
                namespace,
                key,
                expected_version,
                value_json,
                updated_by,
            } => match self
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
            },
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
            IpcRequest::TaskList {
                project_id,
                status,
                lane,
                task_id,
                limit,
            } => Ok(IpcResponse::Tasks(
                self.store
                    .list_tasks_filtered(
                        project_id.as_deref(),
                        status,
                        lane,
                        task_id.as_deref(),
                        limit,
                    )
                    .map_err(err_store)?,
            )),
            IpcRequest::TaskUpsert(spec) => {
                Ok(IpcResponse::Task(scheduler::upsert_task(self, spec).await?))
            }
            IpcRequest::TaskCancel { task_id } => Ok(IpcResponse::Task(
                scheduler::cancel_task(self, &task_id).await?,
            )),
            IpcRequest::TaskDelete { task_id } => {
                scheduler::delete_task(self, &task_id).await?;
                Ok(IpcResponse::ack(format!("deleted_task:{task_id}")))
            }
            IpcRequest::TaskSubmitPow { task_id, pow } => Ok(IpcResponse::Task(
                scheduler::submit_task_pow(self, &task_id, pow).await?,
            )),
            IpcRequest::TaskReviewSubmit {
                task_id,
                reviewer_id,
                winner_candidate,
                summary,
                findings,
            } => Ok(IpcResponse::Task(
                scheduler::submit_task_review(
                    self,
                    &task_id,
                    reviewer_id,
                    winner_candidate,
                    summary,
                    findings,
                )
                .await?,
            )),
            IpcRequest::TaskAdjudicateFinding {
                task_id,
                round,
                finding_index,
                adjudication,
                note,
            } => Ok(IpcResponse::Task(
                scheduler::adjudicate_finding(
                    self,
                    &task_id,
                    round,
                    finding_index,
                    adjudication,
                    note,
                )
                .await?,
            )),
            IpcRequest::TaskRunRatchets { task_id } => Ok(IpcResponse::RatchetResults(
                scheduler::run_ratchets_for_task(self, &task_id).await?,
            )),
            IpcRequest::WorkerRunList {
                project_id,
                task_id,
                orchestration_run_id,
                status,
                limit,
            } => Ok(IpcResponse::WorkerRuns(
                self.store
                    .list_worker_runs_filtered(
                        project_id.as_deref(),
                        task_id.as_deref(),
                        orchestration_run_id.as_deref(),
                        status,
                        limit,
                    )
                    .map_err(err_store)?,
            )),
            IpcRequest::WorkerRunGet { run_id } => {
                let run = self
                    .store
                    .get_worker_run(&run_id)
                    .map_err(err_store)?
                    .ok_or_else(|| ("not_found".into(), format!("worker run not found: {run_id}")))?;
                Ok(IpcResponse::WorkerRun(run))
            }
            IpcRequest::WorkerRunCancel { run_id } => {
                let ok = self.scheduler.request_cancel(&run_id);
                if ok {
                    Ok(IpcResponse::ack(format!("cancelling:{run_id}")))
                } else {
                    Err(("not_found".into(), format!("active worker run not found: {run_id}")))
                }
            }
            IpcRequest::WorkerTerminalAttach { run_id, .. } => {
                let ev = self.worker_snapshot_event(&run_id).ok_or_else(|| {
                    (
                        "not_found".into(),
                        format!("no terminal stream for worker run: {run_id}"),
                    )
                })?;
                self.emit_event(ev);
                Ok(IpcResponse::ack(format!("attached_worker:{run_id}")))
            }
            IpcRequest::ScopeLeaseList { project_id } => Ok(IpcResponse::ScopeLeases(
                self.scheduler.list_leases(project_id.as_deref()),
            )),
            IpcRequest::ShimCheck {
                bot_id,
                program,
                args,
                cwd,
            } => collab::check_shim(self, &bot_id, &program, &args, &cwd).await,
            IpcRequest::QuotaProbeNow => Ok(IpcResponse::Quota(self.probe_quota_now().await)),
            IpcRequest::SleepytokenTick { project_id } => Ok(IpcResponse::Sleepytoken(
                bot_hub::sleepytoken_tick(self, &project_id).await?,
            )),
            IpcRequest::CapabilityList {
                kind,
                project_id,
                query,
            } => Ok(IpcResponse::Capabilities(collab::capability_list(
                self,
                kind,
                project_id.as_deref(),
                query.as_deref(),
            )?)),
            IpcRequest::CapabilityGet {
                kind,
                id,
                project_id,
                version,
            } => Ok(IpcResponse::Capability(collab::capability_get(
                self,
                kind,
                &id,
                project_id.as_deref(),
                version,
            )?)),
            IpcRequest::CapabilitySave {
                kind,
                id,
                layer,
                project_id,
                content,
                note,
            } => Ok(IpcResponse::Capability(collab::capability_save(
                self,
                kind,
                &id,
                layer,
                project_id.as_deref(),
                &content,
                note.as_deref(),
            )?)),
            IpcRequest::CapabilityDeleteOverride {
                kind,
                id,
                layer,
                project_id,
            } => {
                let removed = collab::capability_delete_override(
                    self,
                    kind,
                    &id,
                    layer,
                    project_id.as_deref(),
                )?;
                Ok(IpcResponse::ack(format!("deleted:{removed}")))
            }
            IpcRequest::CapabilityVersions {
                kind,
                id,
                layer,
                project_id,
            } => Ok(IpcResponse::CapabilityVersions(collab::capability_versions(
                self,
                kind,
                &id,
                layer,
                project_id.as_deref(),
            )?)),
            IpcRequest::CapabilityRollback {
                kind,
                id,
                layer,
                project_id,
                target_version,
            } => Ok(IpcResponse::Capability(collab::capability_rollback(
                self,
                kind,
                &id,
                layer,
                project_id.as_deref(),
                target_version,
            )?)),
            IpcRequest::SkillImportDir {
                src_dir,
                layer,
                project_id,
            } => Ok(IpcResponse::SkillImported(
                collab::skill_import_dir(self, &src_dir, layer, project_id.as_deref()).await?,
            )),
            IpcRequest::SkillSetScriptTrust {
                skill_id,
                layer,
                project_id,
                trusted,
            } => {
                collab::skill_set_script_trust(
                    self,
                    &skill_id,
                    layer,
                    project_id.as_deref(),
                    trusted,
                )
                .await?;
                Ok(IpcResponse::ack(format!("trust:{skill_id}:{trusted}")))
            }
            IpcRequest::SkillListForContext {
                project_id,
                bot_id,
                run_id,
                bundle_hash,
            } => Ok(IpcResponse::SkillsForContext(collab::skill_list_for_context(
                self,
                project_id.as_deref(),
                bot_id.as_deref(),
                run_id.as_deref(),
                bundle_hash.as_deref(),
            )?)),
            IpcRequest::SkillRead {
                skill_id,
                subpath,
                project_id,
                caller_id,
                bundle_hash,
            } => {
                collab::skill_read(
                    self,
                    &skill_id,
                    subpath.as_deref(),
                    project_id.as_deref(),
                    caller_id,
                    bundle_hash.as_deref(),
                )
                .await
            }
            IpcRequest::CapabilityBindingUpsert(binding) => Ok(IpcResponse::CapabilityBinding(
                collab::capability_binding_upsert(self, binding).await?,
            )),
            IpcRequest::CapabilityBindingDelete { binding_id } => {
                let removed = self
                    .store
                    .delete_capability_binding(&binding_id)
                    .await
                    .map_err(err_store)?;
                Ok(IpcResponse::ack(format!("deleted:{removed}")))
            }
            IpcRequest::CapabilityBindingList { project_id } => {
                Ok(IpcResponse::CapabilityBindings(
                    self.store
                        .list_capability_bindings(project_id.as_deref())
                        .map_err(err_store)?,
                ))
            }
            IpcRequest::CapabilityPreview {
                project_id,
                role,
                bot_id,
                task_spec,
            } => Ok(IpcResponse::CapabilityPreview(collab::capability_preview(
                self,
                &project_id,
                role,
                bot_id.as_deref(),
                task_spec,
            )?)),
            IpcRequest::TemplateExport { project_id, dest } => Ok(IpcResponse::PathResult {
                path: collab::template_export(self, &project_id, &dest)?,
            }),
            IpcRequest::TemplateImport { src, repo_path } => Ok(IpcResponse::Project(
                collab::template_import(self, &src, &repo_path).await?,
            )),
            IpcRequest::RemoteToggle { enabled, password } => {
                let status = self
                    .remote
                    .toggle(enabled, password, Arc::clone(self))
                    .await
                    .map_err(|e| ("remote_error".into(), e))?;
                Ok(IpcResponse::RemoteStatus(status))
            }
            IpcRequest::OrchestrationStart(spec) => Ok(IpcResponse::OrchestrationRun(
                Box::pin(crate::orchestrator::start_run(self, spec)).await?,
            )),
            IpcRequest::OrchestrationList {
                project_id,
                strategy,
                status,
                limit,
            } => Ok(IpcResponse::OrchestrationRuns(
                crate::orchestrator::list_runs(
                    self,
                    project_id.as_deref(),
                    strategy,
                    status,
                    limit,
                )?,
            )),
            IpcRequest::OrchestrationGet { run_id } => Ok(IpcResponse::OrchestrationRun(
                crate::orchestrator::get_run(self, &run_id)?,
            )),
            IpcRequest::OrchestrationCancel { run_id } => Ok(IpcResponse::OrchestrationRun(
                Box::pin(crate::orchestrator::cancel_run(self, &run_id)).await?,
            )),
            IpcRequest::OrchestrationAuditSubmit {
                run_id,
                milestone_scope,
                layer,
                approved,
                summary,
                findings,
                winner_candidate,
            } => Ok(IpcResponse::AuditVerdict(
                Box::pin(crate::orchestrator::submit_audit(
                    self,
                    principal,
                    &run_id,
                    &milestone_scope,
                    layer,
                    approved,
                    summary,
                    findings,
                    winner_candidate,
                ))
                .await?,
            )),
            IpcRequest::SwarmBusPost {
                run_id,
                channel,
                kind,
                content,
                mentions,
                reply_to_seq,
                requires_ack,
            } => Ok(IpcResponse::SwarmBusMessage(
                Box::pin(crate::orchestrator::bus::post_bus_message(
                    self,
                    principal,
                    &run_id,
                    channel,
                    kind,
                    content,
                    mentions,
                    reply_to_seq,
                    requires_ack,
                ))
                .await?,
            )),
            IpcRequest::SwarmBusRead {
                run_id,
                channel,
                since_seq,
                limit,
                mention_target,
            } => Ok(IpcResponse::SwarmBusMessages(
                crate::orchestrator::bus::read_bus_messages(
                    self,
                    &run_id,
                    channel.as_deref(),
                    since_seq,
                    limit,
                    mention_target.as_deref(),
                )?,
            )),
            IpcRequest::SwarmBusAck { run_id, seq } => Ok(IpcResponse::SwarmBusMessage(
                Box::pin(crate::orchestrator::bus::ack_bus_message(
                    self, principal, &run_id, seq,
                ))
                .await?,
            )),
            IpcRequest::OrchestrationPause { run_id, reason } => Ok(IpcResponse::OrchestrationRun(
                Box::pin(crate::orchestrator::teamwork::pause_run(self, &run_id, reason)).await?,
            )),
            IpcRequest::OrchestrationResume {
                run_id,
                steering_note,
                add_constraints,
                budget_top_up,
                retry_milestone_id,
            } => Ok(IpcResponse::OrchestrationRun(
                Box::pin(crate::orchestrator::teamwork::resume_run(
                    self,
                    &run_id,
                    steering_note,
                    add_constraints,
                    budget_top_up,
                    retry_milestone_id,
                ))
                .await?,
            )),
            IpcRequest::OrchestrationRotate { run_id, reason } => {
                let ho = Box::pin(crate::orchestrator::handoff_ops::rotate_generation(
                    self,
                    &run_id,
                    reason.as_deref().unwrap_or("manual_rotate"),
                    true,
                ))
                .await?;
                Ok(IpcResponse::GenerationHandoff(Some(ho)))
            }
            IpcRequest::OrchestrationProposePlan { run_id, proposal } => {
                Ok(IpcResponse::OrchestrationRun(
                    Box::pin(crate::orchestrator::teamwork::propose_plan(
                        self, principal, &run_id, proposal,
                    ))
                    .await?,
                ))
            }
            IpcRequest::OrchestrationApprovePlan {
                run_id,
                approved,
                note,
            } => Ok(IpcResponse::OrchestrationRun(
                Box::pin(crate::orchestrator::teamwork::approve_plan(
                    self, &run_id, approved, note,
                ))
                .await?,
            )),
            IpcRequest::OrchestrationApproveRatchet {
                run_id,
                proposed_ratchet_id,
                approved,
                note,
            } => Ok(IpcResponse::ProposedRatchet(
                Box::pin(crate::orchestrator::teamwork::approve_ratchet(
                    self,
                    &run_id,
                    &proposed_ratchet_id,
                    approved,
                    note,
                ))
                .await?,
            )),
            IpcRequest::OrchestrationAdjudicateFinding {
                run_id,
                milestone_scope,
                audit_attempt,
                layer,
                finding_index,
                adjudication,
                note,
            } => Ok(IpcResponse::AuditVerdict(
                Box::pin(crate::orchestrator::audit::adjudicate_finding(
                    self,
                    &run_id,
                    &milestone_scope,
                    audit_attempt,
                    layer,
                    finding_index,
                    adjudication,
                    note,
                ))
                .await?,
            )),
            IpcRequest::OrchestrationHandoffGet {
                run_id,
                generation,
                handoff_id,
            } => Ok(IpcResponse::GenerationHandoff(
                crate::orchestrator::handoff_ops::get_handoff(
                    self,
                    &run_id,
                    generation,
                    handoff_id.as_deref(),
                )?,
            )),
        }
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.scheduler.cancel_all();
        self.remote.shutdown().await;
        release_bot_sessions_on_shutdown(self);
        let _ = self.store.flush().await;
        let _ = fs::remove_file(self.paths.pid_file());
    }
}

pub(crate) fn augmented_user_path() -> OsString {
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

            std::env::join_paths(dirs).unwrap_or_else(|_| {
                std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"))
            })
        })
        .clone()
}

pub(crate) fn err_store(e: swarmoo_store::StoreError) -> (String, String) {
    ("store_error".into(), e.to_string())
}

pub(crate) fn err_serde(e: serde_json::Error) -> (String, String) {
    ("serde_error".into(), e.to_string())
}
