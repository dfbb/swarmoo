use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use swarmoo_cli_adapter::{
    ProfileSpec, SUBMIT_DELAY, StateDetector, build_launch_plan, is_bare_profile_default,
    plan_injection,
};
use swarmoo_core::{
    BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage, Config, EngineKind,
    EventStatus, InboxCategory, InboxItem, InboxNew, InboxScope, InboxStatus, IpcEvent,
    IpcRequest, IpcResponse, ModelSlot, ModelTieringConfig, PRIORITY_ADMIN, PRIORITY_HUMAN,
    PRIORITY_WORKER, PaseoMode, PowEvidence, Project, ProjectSpec, QuotaSnapshot, SafetyMode,
    SwarmooPaths, TaskSpec, TaskStatus, WorkspaceSnapshot, i18n,
};
use swarmoo_memory::{
    DEFAULT_ROTATION_THRESHOLD, HandoffInput, HotContextInput, build_handoff_md,
    compile_hot_context, evaluate_rotation, search_cold, search_warm,
};
use swarmoo_prompts::{
    PromptRegistry, ProjectExportSource, TemplateBotExport, WorkspaceTemplate,
    export_project_template, import_project_template,
};
use swarmoo_pty::{PtyOutputMsg, PtySize, PtySpawnOpts};
use swarmoo_quota::{
    AccountCandidate, HandoffRequest, OsProbeEnv, ProbeEnv, RateLimitMatcher, ResetHookScheduler,
    SleepytokenContext, collect_candidates, evaluate_trigger, merge_project_tiering,
    needs_handoff, probe_all, resolve_slot, select_handoff, validate_tiering,
};
use swarmoo_store::{
    CasResult, CostLedgerEntry, EventNew, SwarmooStore, bot_namespace, issue_canonical_swarm_id,
    issue_canonical_task_id, issue_task_key, project_namespace, swarm_namespace,
};
use swarmoo_vt::{OscEvent, Terminal};
use swarmoo_worktree::{
    CommandContext, CommandVerdict, DEFAULT_SHIM_TOOLS, PolicyMode, WorktreeCreateOptions,
    WorktreeManager, WorkspaceConfig, bootstrap_workspace, build_shim_env, check_write_allowlist,
    evaluate_command, generate_shims, run_git, safe_git_command,
};
use tokio::sync::{broadcast, oneshot, watch};
use uuid::Uuid;

use crate::pty_backend::{NativePtyBackend, PtyBackend, PtySession};
use crate::remote::RemoteActor;
use crate::remote_hook::{RemoteContext, RemoteController};
use crate::service::AntiSleepController;

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const DEFAULT_SCROLLBACK: usize = 10_000;
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 36;

#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub submit_delay: Duration,
    pub breaker_max_errors: u32,
    pub breaker_max_turns: u32,
    pub breaker_stall_secs: i64,
    pub enable_os_inhibit: bool,
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            submit_delay: SUBMIT_DELAY,
            breaker_max_errors: 3,
            breaker_max_turns: 40,
            breaker_stall_secs: 300,
            enable_os_inhibit: true,
        }
    }
}

pub struct DaemonDeps {
    pub pty_backend: Arc<dyn PtyBackend>,
    pub probe_env: Arc<dyn ProbeEnv>,
    pub remote: Arc<dyn RemoteController>,
    pub options: DaemonOptions,
}

impl Default for DaemonDeps {
    fn default() -> Self {
        Self {
            pty_backend: Arc::new(NativePtyBackend),
            probe_env: Arc::new(OsProbeEnv),
            remote: Arc::new(RemoteActor::new()),
            options: DaemonOptions::default(),
        }
    }
}

struct BotRuntime {
    session: Box<dyn PtySession>,
    terminal: Terminal,
    detector: StateDetector,
    seq: u64,
    last_state: BotState,
    last_error_fingerprint: Option<String>,
    error_streak: u32,
    turns: u32,
    last_progress_ts: i64,
    read_only: bool,
    inhibiting: bool,
    branch: Option<String>,
    worktree_path: Option<PathBuf>,
    primary_repo: Option<PathBuf>,
}

pub struct DaemonCore {
    paths: SwarmooPaths,
    store: SwarmooStore,
    worktrees: WorktreeManager,
    prompts: PromptRegistry,
    pty_backend: Arc<dyn PtyBackend>,
    probe_env: Arc<dyn ProbeEnv>,
    remote: Arc<dyn RemoteController>,
    options: DaemonOptions,
    rt_handle: Option<tokio::runtime::Handle>,
    config: Mutex<Config>,
    last_quota: Mutex<QuotaSnapshot>,
    reset_scheduler: Mutex<ResetHookScheduler>,
    sessions: Mutex<HashMap<String, BotRuntime>>,
    pending_approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    preempted_bots: Mutex<HashSet<String>>,
    rate_matcher: RateLimitMatcher,
    anti_sleep: AntiSleepController,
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
        let core = Arc::new(Self {
            paths,
            store,
            worktrees,
            prompts,
            pty_backend: deps.pty_backend,
            probe_env: deps.probe_env,
            remote: deps.remote,
            options: deps.options,
            rt_handle: tokio::runtime::Handle::try_current().ok(),
            config: Mutex::new(config),
            last_quota: Mutex::new(QuotaSnapshot::default()),
            reset_scheduler: Mutex::new(ResetHookScheduler::new()),
            sessions: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            preempted_bots: Mutex::new(HashSet::new()),
            rate_matcher: RateLimitMatcher::new(&[]),
            anti_sleep: AntiSleepController::new(enable_os_inhibit),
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
            let _ = self
                .attach_runtime_session(
                    &bot,
                    bot.role == BotRole::Reviewer,
                    bot.worktree_path.clone(),
                    None,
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
        let model = self
            .store
            .get_project(&bot.project_id)
            .ok()
            .flatten()
            .and_then(|p| resolve_slot(&self.effective_project_tiering(&p), bot.model_slot).ok())
            .map(|r| r.model);
        let account_source_dir =
            self.resolve_account_source_dir(bot.engine, bot.account_profile.as_deref(), None);
        let session =
            self.spawn_pty_with_profile(bot, &cwd, read_only, account_source_dir, model)?;

        let rt = BotRuntime {
            session,
            terminal: Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, DEFAULT_SCROLLBACK),
            detector: StateDetector::new(bot.engine),
            seq: 0,
            last_state: bot.state,
            last_error_fingerprint: None,
            error_streak: 0,
            turns: 0,
            last_progress_ts: self.now_ts(),
            read_only,
            inhibiting: true,
            branch,
            worktree_path,
            primary_repo,
        };
        self.sessions.lock().insert(bot.id.clone(), rt);
        self.anti_sleep.acquire();
        Ok(())
    }

    fn spawn_pty_with_profile(
        self: &Arc<Self>,
        bot: &Bot,
        cwd: &Path,
        read_only: bool,
        account_source_dir: Option<PathBuf>,
        model: Option<String>,
    ) -> Result<Box<dyn PtySession>, (String, String)> {
        let shim_dir = self.paths.shim_dir(&bot.id);
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
        let _ = generate_shims(&shim_dir, &exe, &DEFAULT_SHIM_TOOLS);
        let current_path =
            std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
        let shim_env = build_shim_env(&shim_dir, &current_path);

        let plan = build_launch_plan(&ProfileSpec {
            paths: self.paths.clone(),
            bot_id: bot.id.clone(),
            project_id: bot.project_id.clone(),
            engine: bot.engine,
            role: bot.role,
            bare_profile: bot.bare_profile,
            read_only,
            mcp_enabled: bot.mcp_enabled,
            swarmoo_exe: exe,
            real_path: shim_env.real_path,
            shim_dir: Some(shim_dir),
            account_source_dir,
            worktree_path: cwd.to_path_buf(),
            model,
        })
        .map_err(|e| ("adapter_error".into(), e.to_string()))?;

        let core_weak = Arc::downgrade(self);
        let bot_id_cb = bot.id.clone();
        self.pty_backend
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
                        core.on_pty_output(&bot_id_cb, msg);
                    }
                }),
            )
            .map_err(|e| ("pty_error".into(), e.to_string()))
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
        let roots = self.probe_env.quota_roots();
        let candidates = match engine {
            EngineKind::Codex => &roots.codex_homes,
            EngineKind::ClaudeCode => &roots.claude_config_dirs,
            _ => return None,
        };
        if let Some(profile) = account_profile
            && let Some(matched) = candidates.iter().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == profile)
            })
        {
            return Some(matched.clone());
        }
        candidates.first().cloned()
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    pub fn store(&self) -> &SwarmooStore {
        &self.store
    }

    pub fn remote(&self) -> &Arc<dyn RemoteController> {
        &self.remote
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

    fn now_ts(&self) -> i64 {
        self.probe_env.now_utc().timestamp()
    }

    pub fn emit_event(&self, event: IpcEvent) {
        let _ = self.event_tx.send(event);
    }

    pub fn pty_snapshot_event(&self, bot_id: &str, cols: u16, rows: u16) -> Option<IpcEvent> {
        let mut g = self.sessions.lock();
        let rt = g.get_mut(bot_id)?;
        let _ = rt.session.resize(cols, rows);
        rt.terminal.resize(cols, rows);
        Some(IpcEvent::PtySnapshot {
            bot_id: bot_id.to_string(),
            cols,
            rows,
            vt_replay: rt.terminal.format_vt_replay(),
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
            IpcRequest::Ping => Ok(IpcResponse::Ok(json!({ "pong": true }))),
            IpcRequest::DaemonStop => {
                self.shutdown_signal();
                Ok(IpcResponse::Ok(json!({ "stopping": true })))
            }
            IpcRequest::GetSnapshot => Ok(IpcResponse::Ok(
                serde_json::to_value(self.build_snapshot()?).map_err(err_serde)?,
            )),
            IpcRequest::ConfigGet => Ok(IpcResponse::Ok(
                serde_json::to_value(self.config.lock().clone()).map_err(err_serde)?,
            )),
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
                Ok(IpcResponse::Ok(
                    serde_json::to_value(updated).map_err(err_serde)?,
                ))
            }
            IpcRequest::ProjectUpsert(spec) => {
                let project = self.upsert_project_and_ensure_admin(spec).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(project).map_err(err_serde)?,
                ))
            }
            IpcRequest::BotSpawn(spec) => {
                let bot = self.spawn_bot(spec).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(bot).map_err(err_serde)?,
                ))
            }
            IpcRequest::BotTeardown { bot_id } => {
                self.teardown_bot(&bot_id, true).await?;
                Ok(IpcResponse::Ok(json!({ "torn_down": bot_id })))
            }
            IpcRequest::BotHookReport { bot_id, state_hint } => {
                self.apply_hook_report(&bot_id, state_hint).await?;
                Ok(IpcResponse::Ok(json!({ "bot_id": bot_id, "state": state_hint })))
            }
            IpcRequest::PtyAttach { bot_id, cols, rows } => {
                let ev = self
                    .pty_snapshot_event(&bot_id, cols, rows)
                    .ok_or_else(|| ("not_found".into(), format!("no active PTY for {bot_id}")))?;
                self.emit_event(ev);
                Ok(IpcResponse::Ok(json!({ "attached": bot_id })))
            }
            IpcRequest::PtyInput { bot_id, bytes } => {
                // Hard interrupt (0x03 Ctrl+C) and interactive keys bypass event_queue immediately.
                let res = {
                    let g = self.sessions.lock();
                    match g.get(&bot_id) {
                        Some(rt) => rt.session.write_all(&bytes),
                        None => {
                            return Err((
                                "not_found".into(),
                                format!("no active PTY for {bot_id}"),
                            ));
                        }
                    }
                };
                res.map_err(|e| ("io_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(json!({ "written": bytes.len() })))
            }
            IpcRequest::PtyResize { bot_id, cols, rows } => {
                let mut g = self.sessions.lock();
                let rt = g
                    .get_mut(&bot_id)
                    .ok_or_else(|| ("not_found".into(), format!("no active PTY for {bot_id}")))?;
                rt.session
                    .resize(cols, rows)
                    .map_err(|e| ("io_error".into(), e.to_string()))?;
                rt.terminal.resize(cols, rows);
                Ok(IpcResponse::Ok(json!({ "resized": [cols, rows] })))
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
                Ok(IpcResponse::Ok(
                    serde_json::to_value(msg).map_err(err_serde)?,
                ))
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
                Ok(IpcResponse::Ok(
                    serde_json::to_value(msgs).map_err(err_serde)?,
                ))
            }
            IpcRequest::InboxSend(new_item) => {
                let item = self.send_inbox(new_item).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(item).map_err(err_serde)?,
                ))
            }
            IpcRequest::InboxList {
                scope,
                project_id,
                bot_id,
            } => {
                let items = if scope == "bot" {
                    let target = bot_id.as_deref().unwrap_or("");
                    self.store
                        .list_bot_inbox(target, None)
                        .map_err(err_store)?
                } else {
                    self.store
                        .list_user_inbox(project_id.as_deref(), None)
                        .map_err(err_store)?
                };
                Ok(IpcResponse::Ok(
                    serde_json::to_value(items).map_err(err_serde)?,
                ))
            }
            IpcRequest::InboxResolve {
                item_id,
                approved,
                note,
            } => {
                let resolved = self.resolve_inbox(&item_id, approved, note).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(resolved).map_err(err_serde)?,
                ))
            }
            IpcRequest::BbGet { namespace, key } => {
                let entry = self
                    .store
                    .get_blackboard(&namespace, &key)
                    .map_err(err_store)?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(entry).map_err(err_serde)?,
                ))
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
                    CasResult::Ok(entry) => Ok(IpcResponse::Ok(
                        serde_json::to_value(entry).map_err(err_serde)?,
                    )),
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
                Ok(IpcResponse::Ok(
                    serde_json::to_value(hits).map_err(err_serde)?,
                ))
            }
            IpcRequest::TaskUpsert(spec) => {
                let task = self.upsert_task(spec).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(task).map_err(err_serde)?,
                ))
            }
            IpcRequest::PaseoStart {
                project_id,
                mode,
                goal,
            } => {
                let result = self.start_paseo(&project_id, mode, &goal).await?;
                Ok(IpcResponse::Ok(result))
            }
            IpcRequest::TaskSubmitPow { task_id, pow } => {
                let task = self.submit_task_pow(&task_id, pow).await?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(task).map_err(err_serde)?,
                ))
            }
            IpcRequest::ShimCheck {
                bot_id,
                program,
                args,
                cwd,
            } => Ok(self.check_shim(&bot_id, &program, &args, &cwd).await?),
            IpcRequest::QuotaProbeNow => {
                let snap = self.probe_quota_now().await;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(snap).map_err(err_serde)?,
                ))
            }
            IpcRequest::SleepytokenTick { project_id } => {
                let res = self.sleepytoken_tick(&project_id).await?;
                Ok(IpcResponse::Ok(res))
            }
            IpcRequest::PromptList => {
                let list = self
                    .prompts
                    .list()
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(list).map_err(err_serde)?,
                ))
            }
            IpcRequest::PromptSave { role, content } => {
                let rec = self
                    .prompts
                    .save_override(&role, &content)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(rec).map_err(err_serde)?,
                ))
            }
            IpcRequest::PromptReset { role } => {
                let rec = self
                    .prompts
                    .reset(&role)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(rec).map_err(err_serde)?,
                ))
            }
            IpcRequest::PromptExportZip { dest } => {
                let out = self
                    .prompts
                    .export_zip(&dest)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(json!({ "path": out })))
            }
            IpcRequest::PromptImportZip { src } => {
                let backup = self
                    .prompts
                    .import_zip(&src)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(json!({ "backup": backup })))
            }
            IpcRequest::PromptRollback { backup_name } => {
                let recs = self
                    .prompts
                    .rollback(&backup_name)
                    .map_err(|e| ("prompt_error".into(), e.to_string()))?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(recs).map_err(err_serde)?,
                ))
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
                Ok(IpcResponse::Ok(json!({ "path": out })))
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
                let ws_non_empty = !imported.workspace.env_files.is_empty()
                    || !imported.workspace.readonly_mounts.is_empty()
                    || !imported.workspace.cache_links.is_empty()
                    || !imported.workspace.write_allowlist.is_empty();
                if ws_non_empty && !ws_path.exists() {
                    let mut yaml = String::new();
                    if !imported.workspace.env_files.is_empty() {
                        yaml.push_str("env_files:\n");
                        for f in &imported.workspace.env_files {
                            yaml.push_str(&format!("  - \"{f}\"\n"));
                        }
                    }
                    if !imported.workspace.readonly_mounts.is_empty() {
                        yaml.push_str("readonly_mounts:\n");
                        for f in &imported.workspace.readonly_mounts {
                            yaml.push_str(&format!("  - \"{f}\"\n"));
                        }
                    }
                    if !imported.workspace.cache_links.is_empty() {
                        yaml.push_str("cache_links:\n");
                        for f in &imported.workspace.cache_links {
                            yaml.push_str(&format!("  - \"{f}\"\n"));
                        }
                    }
                    if !imported.workspace.write_allowlist.is_empty() {
                        yaml.push_str("write_allowlist:\n");
                        for f in &imported.workspace.write_allowlist {
                            yaml.push_str(&format!("  - \"{f}\"\n"));
                        }
                    }
                    let _ = fs::write(&ws_path, yaml);
                }
                Ok(IpcResponse::Ok(
                    serde_json::to_value(project).map_err(err_serde)?,
                ))
            }
            IpcRequest::RemoteToggle { enabled, password } => {
                let status = self
                    .remote
                    .toggle(
                        enabled,
                        password,
                        RemoteContext {
                            core: Arc::clone(self),
                        },
                    )
                    .await
                    .map_err(|e| ("remote_error".into(), e))?;
                Ok(IpcResponse::Ok(
                    serde_json::to_value(status).map_err(err_serde)?,
                ))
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
                    mcp_enabled: false,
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
        let nickname = spec.nickname.unwrap_or_else(|| {
            let pool = i18n::nickname_pool(locale);
            pool[id.len() % pool.len()].to_string()
        });
        let bare_profile = spec.bare_profile || is_bare_profile_default(spec.role);
        let read_only = spec.role == BotRole::Reviewer;
        let tiering = self.effective_project_tiering(&project);
        let model = resolve_slot(&tiering, spec.model_slot)
            .map_err(|e| ("tiering_denied".into(), e.to_string()))?
            .model;

        let (worktree_path, branch) = if let Some(existing_wt) = existing_worktree_path {
            (Some(existing_wt), spec.branch.clone())
        } else if let Some(slug) = spec.worktree_slug.as_deref() {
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
        let session =
            self.spawn_pty_with_profile(&bot, &cwd, read_only, account_source_dir, Some(model))?;
        let rt = BotRuntime {
            session,
            terminal: Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, DEFAULT_SCROLLBACK),
            detector: StateDetector::new(spec.engine),
            seq: 0,
            last_state: BotState::Idle,
            last_error_fingerprint: None,
            error_streak: 0,
            turns: 0,
            last_progress_ts: self.now_ts(),
            read_only,
            inhibiting: true,
            branch,
            worktree_path,
            primary_repo: Some(project.primary_repo_path),
        };
        // Register runtime BEFORE awaiting SQLite upsert so fast CLI banners are never dropped.
        self.sessions.lock().insert(id.clone(), rt);
        self.anti_sleep.acquire();
        if let Err(err) = self.store.upsert_bot(bot.clone()).await {
            if let Some(mut rt) = self.sessions.lock().remove(&id) {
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

    fn on_pty_output(&self, bot_id: &str, msg: PtyOutputMsg) {
        match msg {
            PtyOutputMsg::Data(bytes) => {
                let (seq, new_state, rate_limited) = {
                    let mut g = self.sessions.lock();
                    let Some(rt) = g.get_mut(bot_id) else {
                        return;
                    };
                    rt.terminal.feed(&bytes);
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
                    let detected = rt.detector.detect_from_terminal(&rt.terminal, &titles);
                    let text = String::from_utf8_lossy(&bytes);
                    let limited =
                        self.rate_matcher
                            .hit(&text, swarmoo_quota::ExitStatus::Ok, 0);
                    let target_state = if limited {
                        BotState::Sleeping
                    } else {
                        detected
                    };
                    let changed = if target_state != rt.last_state {
                        rt.last_state = target_state;
                        Some(target_state)
                    } else {
                        None
                    };
                    rt.last_progress_ts = self.now_ts();
                    (rt.seq, changed, limited)
                };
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
            }
            PtyOutputMsg::Exited(_) => {
                if let Some(rt) = self.sessions.lock().get_mut(bot_id) {
                    rt.last_state = BotState::Done;
                    release_inhibition(rt, &self.anti_sleep);
                }
                self.persist_bot_state_async(bot_id, BotState::Done);
                self.emit_event(IpcEvent::BotStateChanged {
                    bot_id: bot_id.to_string(),
                    state: BotState::Done,
                });
            }
        }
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
        &self,
        project_id: &str,
        channel_id: &str,
        sender_id: &str,
        content: &str,
    ) -> Result<ChatMessage, (String, String)> {
        let priority = if sender_id == "human" {
            PRIORITY_HUMAN
        } else if let Ok(Some(bot)) = self.store.get_bot(sender_id) {
            match bot.role {
                BotRole::Human => PRIORITY_HUMAN,
                BotRole::Admin => PRIORITY_ADMIN,
                BotRole::Worker | BotRole::Reviewer => PRIORITY_WORKER,
            }
        } else {
            PRIORITY_WORKER
        };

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

        if sender_id == "human" {
            let bots = self
                .store
                .list_bots(Some(project_id))
                .map_err(err_store)?;
            let mut targets = parse_mentions(content, &bots);
            if targets.is_empty()
                && let Some(admin) = bots.into_iter().find(|b| b.role == BotRole::Admin)
            {
                targets.push(admin.id);
            }
            for target_id in targets {
                self.preempted_bots.lock().insert(target_id.clone());
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, target_id),
                        kind: "prompt".into(),
                        target_bot_id: Some(target_id),
                        priority: PRIORITY_HUMAN,
                        payload_json: json!({ "text": content, "channel_id": channel_id }).to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
        } else if sender_id != "daemon" {
            let bots = self
                .store
                .list_bots(Some(project_id))
                .map_err(err_store)?;
            for target_id in parse_mentions(content, &bots) {
                self.store
                    .enqueue_event(EventNew {
                        dedup_key: format!("chat:{}:{}", msg.id, target_id),
                        kind: "prompt".into(),
                        target_bot_id: Some(target_id),
                        priority,
                        payload_json: json!({ "text": content, "channel_id": channel_id }).to_string(),
                        created_at: msg.created_at,
                    })
                    .await
                    .map_err(err_store)?;
            }
        }
        Ok(msg)
    }

    async fn send_inbox(&self, new_item: InboxNew) -> Result<InboxItem, (String, String)> {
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
            self.store
                .enqueue_event(EventNew {
                    dedup_key: format!("inbox:{}:{target_id}", item.id),
                    kind: "inbox_wake".into(),
                    target_bot_id: Some(target_id),
                    priority: item.priority,
                    payload_json: json!({
                        "text": format!("[Inbox {:?}] {}", item.category, item.payload_json),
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
        if let Some(tx) = self.pending_approvals.lock().remove(item_id) {
            let _ = tx.send(approved);
        }
        self.emit_event(IpcEvent::InboxUpdated {
            item_id: resolved.id.clone(),
            scope: format!("{:?}", resolved.scope).to_lowercase(),
        });
        Ok(resolved)
    }

    /// Consumes the next highest-priority dispatchable event from `event_queue`,
    /// enforcing Human soft-preemption and the `WaitingHuman` PTY guard.
    pub async fn dispatch_next_event(&self, now: i64) -> Result<Option<String>, (String, String)> {
        let mut deferred = Vec::new();
        let mut dispatched = None;

        while let Some(ev) = self.store.dequeue_next_event(now).await.map_err(err_store)? {
            let Some(target) = ev.target_bot_id.clone() else {
                self.store.complete_event(&ev.id).await.map_err(err_store)?;
                dispatched = Some(ev.dedup_key);
                break;
            };

            let preempted = self.preempted_bots.lock().contains(&target);
            if preempted && ev.priority < PRIORITY_HUMAN {
                deferred.push(ev);
                continue;
            }

            let state = self
                .sessions
                .lock()
                .get(&target)
                .map(|rt| rt.last_state)
                .unwrap_or(BotState::Idle);
            let payload: Value = serde_json::from_str(&ev.payload_json).unwrap_or_else(|_| json!({}));
            let text = payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or(&ev.payload_json);

            match plan_injection(state, text) {
                swarmoo_cli_adapter::DeliveryPlan::DeferredWaitingHuman => {
                    deferred.push(ev);
                    continue;
                }
                swarmoo_cli_adapter::DeliveryPlan::Ready {
                    paste_bytes,
                    submit_bytes,
                    ..
                } => {
                    let write_paste = self
                        .sessions
                        .lock()
                        .get(&target)
                        .map(|rt| rt.session.write_all(&paste_bytes));
                    if write_paste.is_some() {
                        if !self.options.submit_delay.is_zero() {
                            tokio::time::sleep(self.options.submit_delay).await;
                        }
                        if let Some(rt) = self.sessions.lock().get_mut(&target) {
                            let _ = rt.session.write_all(&submit_bytes);
                            rt.turns += 1;
                        }
                    }
                    if ev.priority >= PRIORITY_HUMAN {
                        self.preempted_bots.lock().remove(&target);
                    }
                    self.store.complete_event(&ev.id).await.map_err(err_store)?;
                    dispatched = Some(ev.dedup_key);
                    break;
                }
            }
        }

        // Restore deferred events to `pending` without penalizing attempts or backoff.
        for ev in deferred {
            let _ = self.store.requeue_event(&ev.id).await;
        }
        Ok(dispatched)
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

    async fn start_paseo(
        self: &Arc<Self>,
        project_id: &str,
        mode: PaseoMode,
        goal: &str,
    ) -> Result<Value, (String, String)> {
        let swarm_id = issue_canonical_swarm_id();
        let task_id = issue_canonical_task_id();
        let slug = format!("paseo-{}", &task_id[task_id.len().saturating_sub(8)..]);
        let branch = format!("swarm/{slug}");
        let engine = match mode {
            PaseoMode::PlanAndDelegate => EngineKind::Codex,
            PaseoMode::LeadSidekick => EngineKind::ClaudeCode,
            PaseoMode::ExecutorAdvisor => EngineKind::Agy,
        };
        let worker = self
            .spawn_bot(BotSpawnSpec {
                id: None,
                project_id: project_id.to_string(),
                nickname: None,
                avatar_id: None,
                engine,
                role: BotRole::Worker,
                model_slot: ModelSlot::Coder,
                safety_mode: None,
                account_profile: None,
                mcp_enabled: true,
                bare_profile: true,
                worktree_slug: Some(slug),
                branch: Some(branch.clone()),
            })
            .await?;

        let task = BlackboardTask {
            id: task_id.clone(),
            project_id: project_id.to_string(),
            swarm_id: Some(swarm_id.clone()),
            title: goal.to_string(),
            deps: vec![],
            assignee_bot_id: Some(worker.id.clone()),
            reviewer_bot_id: None,
            branch: Some(branch),
            status: TaskStatus::InProgress,
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
        };
        self.store.upsert_task(task).await.map_err(err_store)?;

        let (_ns, key) = issue_task_key(project_id, &task_id);
        let _ = self
            .store
            .cas_set_blackboard(
                &swarm_namespace(&swarm_id),
                &key,
                0,
                &json!({ "mode": mode, "goal": goal, "worker": worker.id }).to_string(),
                "daemon",
            )
            .await;

        let _ = self
            .post_chat(
                project_id,
                &format!("swarm:{task_id}"),
                "daemon",
                &format!("Paseo {mode:?} started: {goal}"),
            )
            .await;

        Ok(json!({
            "swarm_id": swarm_id,
            "task_id": task_id,
            "worker_bot_id": worker.id,
        }))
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
                    mcp_enabled: false,
                    bare_profile: true,
                    worktree_slug: None,
                    branch: task.branch.clone(),
                },
                coder_wt,
                None,
            )
            .await?;

        task.status = TaskStatus::ReadyForReview;
        task.pow_status = Some("verified".into());
        task.pow_evidence_json = Some(serde_json::to_string(&pow).map_err(err_serde)?);
        task.reviewer_bot_id = Some(reviewer.id);
        self.store.upsert_task(task.clone()).await.map_err(err_store)?;
        Ok(task)
    }

    pub async fn submit_review_verdict(
        &self,
        task_id: &str,
        approved: bool,
        findings: &str,
    ) -> Result<BlackboardTask, (String, String)> {
        let mut task = self
            .store
            .get_task(task_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("task not found: {task_id}")))?;

        if approved {
            task.status = TaskStatus::Done;
            self.store.upsert_task(task.clone()).await.map_err(err_store)?;
            let _ = self
                .send_inbox(InboxNew {
                    scope: InboxScope::User,
                    target_bot_id: None,
                    project_id: Some(task.project_id.clone()),
                    category: InboxCategory::Deliverable,
                    payload_json: json!({ "task_id": task.id, "title": task.title }).to_string(),
                    pow_evidence_json: task.pow_evidence_json.clone(),
                    priority: PRIORITY_ADMIN,
                })
                .await;
            if let Some(worker_id) = task.assignee_bot_id.as_deref() {
                let _ = self.teardown_bot(worker_id, true).await;
            }
            if let Some(rev_id) = task.reviewer_bot_id.as_deref() {
                let _ = self.teardown_bot(rev_id, false).await;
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

    pub async fn record_bot_error(
        &self,
        bot_id: &str,
        fingerprint: &str,
        duration_ms: u64,
    ) -> Result<bool, (String, String)> {
        let should_trip = {
            let mut g = self.sessions.lock();
            let Some(rt) = g.get_mut(bot_id) else {
                return Err(("not_found".into(), format!("bot session not found: {bot_id}")));
            };
            if rt.last_error_fingerprint.as_deref() == Some(fingerprint) {
                rt.error_streak += 1;
            } else {
                rt.last_error_fingerprint = Some(fingerprint.to_string());
                rt.error_streak = 1;
            }
            rt.error_streak >= self.options.breaker_max_errors
                || rt.turns >= self.options.breaker_max_turns
                || self.now_ts() - rt.last_progress_ts >= self.options.breaker_stall_secs
        };

        if should_trip {
            self.trip_circuit_breaker(bot_id, fingerprint, duration_ms)
                .await?;
        }
        Ok(should_trip)
    }

    async fn trip_circuit_breaker(
        &self,
        bot_id: &str,
        reason: &str,
        duration_ms: u64,
    ) -> Result<(), (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;

        if let Some(rt) = self.sessions.lock().get_mut(bot_id) {
            let _ = rt.session.kill();
            rt.last_state = BotState::Error;
            release_inhibition(rt, &self.anti_sleep);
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
        &self,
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
            .unwrap_or(bot.role == BotRole::Reviewer);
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
                        target_bot_id: None,
                        project_id: Some(project.id),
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

    pub async fn perform_hot_handoff(
        self: &Arc<Self>,
        bot_id: &str,
        candidates: &[AccountCandidate],
        reason: &str,
    ) -> Result<String, (String, String)> {
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let snap = self.last_quota.lock().clone();
        let reserve = self.config.lock().reserve_percent;
        let _ = needs_handoff(&snap, bot.engine, bot.account_profile.as_deref(), reserve);
        let branch = self
            .sessions
            .lock()
            .get(bot_id)
            .and_then(|rt| rt.branch.clone())
            .unwrap_or_else(|| "HEAD".into());

        let decision = select_handoff(HandoffRequest {
            current_engine: bot.engine,
            current_profile: bot.account_profile.as_deref(),
            candidates,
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

        let handoff_md = build_handoff_md(&HandoffInput {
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

        if let Some(rt) = self.sessions.lock().get_mut(&next_bot.id) {
            rt.branch = Some(branch);
            let _ = rt.session.write_all(format!("handoff.md\n{handoff_md}").as_bytes());
        }
        Ok(next_bot.id)
    }

    async fn sleepytoken_tick(
        self: &Arc<Self>,
        project_id: &str,
    ) -> Result<Value, (String, String)> {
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
            return Ok(json!({ "ran": false, "reason": "disabled" }));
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
            return Ok(json!({ "ran": false, "reason": "gate_not_met" }));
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

        Ok(json!({
            "ran": true,
            "bot_id": worker.id,
            "branch": decision.branch,
            "candidate_text": decision.candidate.text,
        }))
    }

    pub async fn rotate_context_if_needed(
        self: &Arc<Self>,
        bot_id: &str,
        used_tokens: usize,
        budget_tokens: usize,
        milestone_complete: bool,
    ) -> Result<bool, (String, String)> {
        let decision = evaluate_rotation(
            used_tokens,
            budget_tokens,
            DEFAULT_ROTATION_THRESHOLD,
            milestone_complete,
        );
        if !decision.should_rotate {
            return Ok(false);
        }
        let bot = self
            .store
            .get_bot(bot_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
        let role_name = match bot.role {
            BotRole::Admin => "admin",
            BotRole::Reviewer => "reviewer",
            BotRole::Worker | BotRole::Human => "worker",
        };
        let hot = compile_hot_context(
            &HotContextInput {
                project_constraints: vec!["Stay within workspace.yaml write_allowlist".into()],
                blackboard_pointers: vec![format!("{}/plan", project_namespace(&bot.project_id))],
                role_card: self
                    .prompts
                    .get(role_name)
                    .map(|p| p.content)
                    .unwrap_or_default(),
            },
            1500,
        );
        let handoff_md = build_handoff_md(&HandoffInput {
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

        let project = self.store.get_project(&bot.project_id).ok().flatten();
        let (wt, read_only) = {
            let mut g = self.sessions.lock();
            if let Some(rt) = g.get_mut(bot_id) {
                let _ = rt.session.kill();
                release_inhibition(rt, &self.anti_sleep);
                (
                    rt.worktree_path
                        .clone()
                        .or_else(|| project.as_ref().map(|p| p.primary_repo_path.clone())),
                    rt.read_only,
                )
            } else {
                (
                    bot.worktree_path
                        .clone()
                        .or_else(|| project.as_ref().map(|p| p.primary_repo_path.clone())),
                    bot.role == BotRole::Reviewer,
                )
            }
        };
        let cwd = wt.unwrap_or_else(|| self.paths.home().to_path_buf());
        let model = project
            .as_ref()
            .and_then(|p| resolve_slot(&self.effective_project_tiering(p), bot.model_slot).ok())
            .map(|r| r.model);
        let account_source_dir =
            self.resolve_account_source_dir(bot.engine, bot.account_profile.as_deref(), None);
        let fresh =
            self.spawn_pty_with_profile(&bot, &cwd, read_only, account_source_dir, model)?;
        let _ = fresh.write_all(format!("{hot}\n\n{handoff_md}").as_bytes());
        if let Some(rt) = self.sessions.lock().get_mut(bot_id) {
            rt.session = fresh;
            rt.terminal = Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, DEFAULT_SCROLLBACK);
            rt.seq = 0;
            rt.turns = 0;
            rt.last_progress_ts = self.now_ts();
            rt.inhibiting = true;
            self.anti_sleep.acquire();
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
            if let Some(mut rt) = self.sessions.lock().remove(&id) {
                let _ = rt.session.kill();
                release_inhibition(&mut rt, &self.anti_sleep);
            }
        }
        let _ = self.store.flush().await;
        let _ = fs::remove_file(self.paths.pid_file());
    }
}

fn release_inhibition(rt: &mut BotRuntime, anti_sleep: &AntiSleepController) {
    if rt.inhibiting {
        rt.inhibiting = false;
        anti_sleep.release();
    }
}

fn parse_mentions(content: &str, bots: &[Bot]) -> Vec<String> {
    let mut out = Vec::new();
    for word in content.split_whitespace() {
        let Some(raw) = word.strip_prefix('@') else {
            continue;
        };
        let token = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
        if token.is_empty() {
            continue;
        }
        if let Some(bot) = bots
            .iter()
            .find(|b| b.id == token || b.nickname.eq_ignore_ascii_case(token))
            && !out.contains(&bot.id)
        {
            out.push(bot.id.clone());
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
