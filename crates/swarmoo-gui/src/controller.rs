use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use swarmoo_core::{
    BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage,
    ConfigPatch, EngineKind, InboxCategory, InboxItem, InboxScope, IpcEvent, IpcRequest,
    IpcResponse, JrpgTheme, Locale, ModelSlot, PaseoMode, PowEvidence, Project, ProjectSpec,
    PromptRecord, SafetyMode, SearchHit, TaskSpec, TaskStatus, WorkspaceSnapshot, i18n,
};

use crate::assets::BubbleKind;
use crate::jrpg::{BubbleMessage, MapHit};
use crate::terminal::{DEFAULT_MAX_SCROLLBACK, TerminalCanvasState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavTab {
    Projects,
    Bots,
    Chat,
    Inbox,
    Kanban,
    Prompts,
    Quota,
    Remote,
    Settings,
}

impl NavTab {
    pub const ALL: [Self; 9] = [
        Self::Projects,
        Self::Bots,
        Self::Chat,
        Self::Inbox,
        Self::Kanban,
        Self::Prompts,
        Self::Quota,
        Self::Remote,
        Self::Settings,
    ];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Projects => "nav.projects",
            Self::Bots => "nav.bots",
            Self::Chat => "nav.chat",
            Self::Inbox => "nav.inbox",
            Self::Kanban => "nav.kanban",
            Self::Prompts => "nav.prompts",
            Self::Quota => "nav.quota",
            Self::Remote => "nav.remote",
            Self::Settings => "nav.settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    CloseKeepDaemon,
    StopDaemonAndExit,
}

#[derive(Debug, Default)]
pub struct KanbanColumns<'a> {
    pub pending: Vec<&'a BlackboardTask>,
    pub in_progress: Vec<&'a BlackboardTask>,
    pub ready_for_review: Vec<&'a BlackboardTask>,
    pub rework: Vec<&'a BlackboardTask>,
    pub done: Vec<&'a BlackboardTask>,
    pub blocked: Vec<&'a BlackboardTask>,
    pub escalated: Vec<&'a BlackboardTask>,
}

#[derive(Debug, Clone)]
pub struct FormDrafts {
    pub proj_name: String,
    pub proj_repo: String,
    pub proj_theme: Option<JrpgTheme>,
    pub proj_safety: Option<SafetyMode>,
    pub paseo_goal: String,
    pub paseo_mode: Option<PaseoMode>,
    pub template_path: String,
    pub template_repo: String,
    pub bot_engine: Option<EngineKind>,
    pub bot_role: Option<BotRole>,
    pub bot_slot: Option<ModelSlot>,
    pub chat_input: String,
    pub channel_input: String,
    pub inbox_note: String,
    pub task_title: String,
    pub pow_cmd: String,
    pub pow_summary: String,
    pub pow_diff: String,
    pub bb_namespace: String,
    pub bb_key: String,
    pub bb_version: String,
    pub bb_value: String,
    pub bb_search_query: String,
    pub prompt_role: String,
    pub prompt_content: String,
    pub prompt_zip_path: String,
    pub prompt_backup_name: String,
    pub remote_password: String,
    pub api_base_url: String,
    pub api_model: String,
    pub api_key_env: String,
    pub hook_cmd: String,
    pub hook_args: String,
    pub hook_pct: String,
    pub hook_window: String,
    pub hook_cooldown: String,
}

impl Default for FormDrafts {
    fn default() -> Self {
        Self {
            proj_name: String::new(),
            proj_repo: String::new(),
            proj_theme: None,
            proj_safety: None,
            paseo_goal: String::new(),
            paseo_mode: None,
            template_path: String::new(),
            template_repo: String::new(),
            bot_engine: None,
            bot_role: None,
            bot_slot: None,
            chat_input: String::new(),
            channel_input: String::new(),
            inbox_note: String::new(),
            task_title: String::new(),
            pow_cmd: "cargo test".into(),
            pow_summary: String::new(),
            pow_diff: String::new(),
            bb_namespace: "project:default".into(),
            bb_key: String::new(),
            bb_version: "0".into(),
            bb_value: "{}".into(),
            bb_search_query: String::new(),
            prompt_role: "worker".into(),
            prompt_content: String::new(),
            prompt_zip_path: String::new(),
            prompt_backup_name: String::new(),
            remote_password: String::new(),
            api_base_url: String::new(),
            api_model: String::new(),
            api_key_env: String::new(),
            hook_cmd: String::new(),
            hook_args: String::new(),
            hook_pct: "10".into(),
            hook_window: "5h".into(),
            hook_cooldown: "300".into(),
        }
    }
}

pub struct GuiController {
    pub snapshot: WorkspaceSnapshot,
    pub locale: Locale,
    pub active_tab: NavTab,
    pub selected_project_id: Option<String>,
    pub selected_bot_id: Option<String>,
    pub selected_channel_id: String,
    pub selected_inbox_id: Option<String>,
    pub chat_messages: Vec<ChatMessage>,
    pub prompts: Vec<PromptRecord>,
    pub prompt_backups: Vec<String>,
    pub search_hits: Vec<SearchHit>,
    pub last_bb_entry: Option<BlackboardEntry>,
    pub keep_daemon_resident_on_close: bool,
    pub status_banner: Option<String>,
    pub connection_status: String,
    pub anim_tick: u64,
    pub drafts: FormDrafts,
    pub terminals: HashMap<String, TerminalCanvasState>,
    pending_requests: VecDeque<IpcRequest>,
}

impl Default for GuiController {
    fn default() -> Self {
        Self::new()
    }
}

impl GuiController {
    pub fn new() -> Self {
        Self {
            snapshot: WorkspaceSnapshot::default(),
            locale: Locale::En,
            active_tab: NavTab::Bots,
            selected_project_id: None,
            selected_bot_id: None,
            selected_channel_id: "main".into(),
            selected_inbox_id: None,
            chat_messages: Vec::new(),
            prompts: Vec::new(),
            prompt_backups: Vec::new(),
            search_hits: Vec::new(),
            last_bb_entry: None,
            keep_daemon_resident_on_close: true,
            status_banner: None,
            connection_status: "connecting".into(),
            anim_tick: 0,
            drafts: FormDrafts::default(),
            terminals: HashMap::new(),
            pending_requests: VecDeque::new(),
        }
    }

    /// Applies an incoming live `IpcEvent` from the Daemon directly to headless GUI state,
    /// updating per-Bot `TerminalCanvasState` replicas, statuses, chat, and refresh cascades.
    pub fn apply_event(&mut self, ev: IpcEvent) {
        match &ev {
            IpcEvent::PtySnapshot {
                bot_id, cols, rows, ..
            } => {
                self.terminals
                    .entry(bot_id.clone())
                    .or_insert_with(|| {
                        TerminalCanvasState::new(*cols, *rows, DEFAULT_MAX_SCROLLBACK)
                    })
                    .apply_event(&ev);
            }
            IpcEvent::PtyOutput { bot_id, .. } => {
                self.terminals
                    .entry(bot_id.clone())
                    .or_insert_with(|| TerminalCanvasState::new(80, 24, DEFAULT_MAX_SCROLLBACK))
                    .apply_event(&ev);
            }
            IpcEvent::BotStateChanged { bot_id, state } => {
                self.apply_bot_state(bot_id, *state);
            }
            IpcEvent::InboxUpdated { .. } => {
                self.refresh_snapshot();
            }
            IpcEvent::ChatMessageAdded(msg) => {
                self.push_chat_message(msg.clone());
            }
        }
    }

    /// Applies a typed `IpcResponse` correlated with its originating `IpcRequest`,
    /// updating controller data, form drafts, status banners, and follow-up refresh requests.
    pub fn apply_response(&mut self, request: IpcRequest, response: IpcResponse) {
        match response {
            IpcResponse::Snapshot(snap) => {
                self.apply_snapshot(snap);
            }
            IpcResponse::ChatMessages(msgs) => {
                self.chat_messages = msgs;
            }
            IpcResponse::ChatMessage(_) => {
                if let IpcRequest::ChatPost {
                    project_id,
                    channel_id,
                    ..
                } = request
                {
                    self.enqueue(IpcRequest::ChatList {
                        project_id,
                        channel_id,
                        limit: 200,
                    });
                }
            }
            IpcResponse::Prompts(list) => {
                if let Some(first) = list.first()
                    && self.drafts.prompt_content.is_empty()
                {
                    self.drafts.prompt_role = first.role.clone();
                    self.drafts.prompt_content = first.content.clone();
                }
                self.prompts = list;
                if matches!(request, IpcRequest::PromptRollback { .. }) {
                    self.status_banner = Some("ok: prompt rollback applied".into());
                }
            }
            IpcResponse::Prompt(rec) => {
                self.status_banner = Some(format!("ok: prompt `{}` updated", rec.role));
                self.list_prompts();
            }
            IpcResponse::BackupResult { backup } => {
                self.drafts.prompt_backup_name = backup.clone();
                self.status_banner = Some(format!("ok: imported (backup={backup})"));
                self.list_prompts();
            }
            IpcResponse::BlackboardEntry(entry) => {
                if let Some(entry) = entry {
                    self.drafts.bb_version = entry.version.to_string();
                    self.drafts.bb_value = entry.value_json.clone();
                    self.last_bb_entry = Some(entry);
                } else {
                    self.last_bb_entry = None;
                    self.status_banner = Some("bb_get: not found".into());
                }
            }
            IpcResponse::SearchHits(hits) => {
                self.search_hits = hits;
            }
            IpcResponse::Project(_)
            | IpcResponse::Bot(_)
            | IpcResponse::InboxItem(_)
            | IpcResponse::Task(_)
            | IpcResponse::PaseoStarted(_)
            | IpcResponse::Config(_)
            | IpcResponse::RemoteStatus(_)
            | IpcResponse::Quota(_)
            | IpcResponse::Sleepytoken(_) => {
                self.status_banner = Some(format!("ok: {}", response.to_payload_json()));
                self.refresh_snapshot();
            }
            IpcResponse::Ack { message } => {
                if matches!(request, IpcRequest::BotTeardown { .. }) {
                    self.refresh_snapshot();
                }
                if !matches!(
                    request,
                    IpcRequest::PtyAttach { .. }
                        | IpcRequest::PtyInput { .. }
                        | IpcRequest::PtyResize { .. }
                        | IpcRequest::Ping
                        | IpcRequest::SubscribeEvents
                ) {
                    self.status_banner = Some(format!("ok: {message}"));
                }
            }
            IpcResponse::PathResult { path } => {
                self.status_banner = Some(format!("ok: {}", path.display()));
            }
            IpcResponse::InboxItems(_) => {}
            IpcResponse::CasConflict {
                current_version,
                current_value_json,
            } => {
                self.status_banner = Some(format!(
                    "CAS conflict (version={current_version}): {current_value_json}"
                ));
            }
            IpcResponse::ShimVerdict { allow, reason, .. } => {
                self.status_banner = Some(format!("shim allow={allow}: {reason:?}"));
            }
            IpcResponse::Error { code, message } => {
                self.status_banner = Some(format!("{code}: {message}"));
            }
        }
    }

    pub fn apply_snapshot(&mut self, snapshot: WorkspaceSnapshot) {
        self.locale = snapshot.config.locale;
        if self.selected_project_id.is_none() {
            self.selected_project_id = snapshot.projects.first().map(|p| p.id.clone());
        }
        if self.selected_bot_id.is_none()
            && let Some(bot_id) = snapshot.bots.first().map(|b| b.id.clone())
        {
            self.selected_bot_id = Some(bot_id.clone());
            self.enqueue(IpcRequest::PtyAttach {
                bot_id,
                cols: 80,
                rows: 24,
            });
        }
        self.snapshot = snapshot;
    }

    pub fn push_chat_message(&mut self, msg: ChatMessage) {
        if !self.chat_messages.iter().any(|m| m.id == msg.id) {
            self.chat_messages.push(msg);
        }
    }

    pub fn apply_bot_state(&mut self, bot_id: &str, state: BotState) {
        if let Some(bot) = self.snapshot.bots.iter_mut().find(|b| b.id == bot_id) {
            bot.state = state;
        } else {
            self.refresh_snapshot();
        }
    }

    pub fn active_project(&self) -> Option<&Project> {
        self.selected_project_id
            .as_deref()
            .and_then(|id| self.snapshot.projects.iter().find(|p| p.id == id))
            .or_else(|| self.snapshot.projects.first())
    }

    pub fn active_project_bots(&self) -> Vec<Bot> {
        let Some(pid) = self.active_project().map(|p| p.id.as_str()) else {
            return self.snapshot.bots.clone();
        };
        self.snapshot
            .bots
            .iter()
            .filter(|b| b.project_id == pid)
            .cloned()
            .collect()
    }

    pub fn active_theme(&self) -> JrpgTheme {
        self.active_project()
            .map(|p| p.jrpg_theme)
            .unwrap_or(JrpgTheme::HeroesDemonLord)
    }

    /// Attention-First Global User Inbox: strictly surfaces only the 4 high-signal categories.
    pub fn visible_user_inbox(&self) -> Vec<&InboxItem> {
        self.snapshot
            .user_inbox
            .iter()
            .filter(|item| item.scope == InboxScope::User && item.category.is_user_facing())
            .collect()
    }

    pub fn folded_inbox_count(&self) -> usize {
        self.snapshot
            .user_inbox
            .iter()
            .filter(|item| item.scope == InboxScope::User && !item.category.is_user_facing())
            .count()
    }

    pub fn kanban_columns(&self) -> KanbanColumns<'_> {
        let pid = self.active_project().map(|p| p.id.as_str());
        let mut cols = KanbanColumns::default();
        for task in self
            .snapshot
            .tasks
            .iter()
            .filter(|t| pid.is_none_or(|p| t.project_id == p))
        {
            match task.status {
                TaskStatus::Pending => cols.pending.push(task),
                TaskStatus::InProgress => cols.in_progress.push(task),
                TaskStatus::ReadyForReview => cols.ready_for_review.push(task),
                TaskStatus::Rework => cols.rework.push(task),
                TaskStatus::Done => cols.done.push(task),
                TaskStatus::Blocked => cols.blocked.push(task),
                TaskStatus::Escalated => cols.escalated.push(task),
            }
        }
        cols
    }

    pub fn bubble_messages(&self) -> Vec<BubbleMessage> {
        let mut out = Vec::new();
        for item in self.visible_user_inbox().into_iter().take(4) {
            let kind = match item.category {
                InboxCategory::Approval | InboxCategory::Decision => BubbleKind::Approval,
                InboxCategory::Blocker => BubbleKind::Blocker,
                InboxCategory::Deliverable => BubbleKind::Deliverable,
                _ => BubbleKind::Chat,
            };
            out.push(BubbleMessage {
                id: item.id.clone(),
                kind,
                from_bot_id: item.target_bot_id.clone(),
                to_bot_id: None,
                label: format!("{:?}", item.category),
            });
        }
        for msg in self.chat_messages.iter().rev().take(3) {
            out.push(BubbleMessage {
                id: msg.id.clone(),
                kind: BubbleKind::Chat,
                from_bot_id: Some(msg.sender_bot_id.clone()),
                to_bot_id: None,
                label: msg.content.chars().take(20).collect(),
            });
        }
        out
    }

    pub fn apply_map_hit(&mut self, hit: MapHit) {
        match hit {
            MapHit::FocusBot(bot_id) => {
                self.selected_bot_id = Some(bot_id.clone());
                self.active_tab = NavTab::Bots;
                self.enqueue(IpcRequest::PtyAttach {
                    bot_id,
                    cols: 80,
                    rows: 24,
                });
            }
            MapHit::OpenMessage { chat_or_inbox_id } => {
                if self
                    .snapshot
                    .user_inbox
                    .iter()
                    .any(|item| item.id == chat_or_inbox_id)
                {
                    self.selected_inbox_id = Some(chat_or_inbox_id);
                    self.active_tab = NavTab::Inbox;
                } else {
                    if let Some(msg) = self
                        .chat_messages
                        .iter()
                        .find(|m| m.id == chat_or_inbox_id)
                    {
                        self.selected_channel_id = msg.channel_id.clone();
                    }
                    self.active_tab = NavTab::Chat;
                }
            }
        }
    }

    pub fn default_nickname(&self) -> &'static str {
        let pool = i18n::nickname_pool(self.locale);
        pool[self.snapshot.bots.len() % pool.len()]
    }

    pub fn enqueue(&mut self, req: IpcRequest) {
        self.pending_requests.push_back(req);
    }

    pub fn drain_requests(&mut self) -> Vec<IpcRequest> {
        self.pending_requests.drain(..).collect()
    }

    pub fn refresh_snapshot(&mut self) {
        self.enqueue(IpcRequest::GetSnapshot);
    }

    pub fn upsert_project(&mut self, spec: ProjectSpec) {
        self.enqueue(IpcRequest::ProjectUpsert(spec));
    }

    pub fn set_project_theme(&mut self, theme: JrpgTheme) {
        if let Some(project) = self.active_project().cloned() {
            self.upsert_project(ProjectSpec {
                id: Some(project.id),
                name: project.name,
                primary_repo_path: project.primary_repo_path,
                readonly_repos: project.readonly_repos,
                safety_mode: project.safety_mode,
                jrpg_theme: theme,
                template_source: project.template_source,
                config_json: Some(project.config_json),
            });
        }
    }

    pub fn start_paseo(&mut self, project_id: impl Into<String>, mode: PaseoMode, goal: impl Into<String>) {
        self.enqueue(IpcRequest::PaseoStart {
            project_id: project_id.into(),
            mode,
            goal: goal.into(),
        });
    }

    pub fn export_template(&mut self, project_id: impl Into<String>, dest: PathBuf) {
        self.enqueue(IpcRequest::TemplateExport {
            project_id: project_id.into(),
            dest,
        });
    }

    pub fn import_template(&mut self, src: PathBuf, repo_path: PathBuf) {
        self.enqueue(IpcRequest::TemplateImport { src, repo_path });
    }

    pub fn spawn_bot(&mut self, mut spec: BotSpawnSpec) {
        if spec.nickname.as_deref().is_none_or(str::is_empty) {
            spec.nickname = Some(self.default_nickname().to_string());
        }
        self.enqueue(IpcRequest::BotSpawn(spec));
    }

    pub fn quick_spawn_bot(&mut self, project_id: impl Into<String>, engine: EngineKind, role: BotRole, slot: ModelSlot) {
        self.spawn_bot(BotSpawnSpec {
            id: None,
            project_id: project_id.into(),
            nickname: None,
            avatar_id: None,
            engine,
            role,
            model_slot: slot,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: None,
            mcp_enabled: false,
            bare_profile: role != BotRole::Admin,
            worktree_slug: None,
            branch: None,
        });
    }

    pub fn teardown_bot(&mut self, bot_id: impl Into<String>) {
        self.enqueue(IpcRequest::BotTeardown {
            bot_id: bot_id.into(),
        });
    }

    pub fn select_chat_channel(&mut self, channel_id: impl Into<String>) {
        self.selected_channel_id = channel_id.into();
        if let Some(pid) = self.active_project().map(|p| p.id.clone()) {
            self.enqueue(IpcRequest::ChatList {
                project_id: pid,
                channel_id: self.selected_channel_id.clone(),
                limit: 200,
            });
        }
    }

    pub fn post_chat(&mut self, project_id: impl Into<String>, content: impl Into<String>) {
        self.enqueue(IpcRequest::ChatPost {
            project_id: project_id.into(),
            channel_id: self.selected_channel_id.clone(),
            sender_id: "human".into(),
            content: content.into(),
        });
    }

    pub fn resolve_inbox(&mut self, item_id: impl Into<String>, approved: bool, note: Option<String>) {
        self.enqueue(IpcRequest::InboxResolve {
            item_id: item_id.into(),
            approved,
            note,
        });
    }

    pub fn upsert_task(&mut self, spec: TaskSpec) {
        self.enqueue(IpcRequest::TaskUpsert(spec));
    }

    pub fn submit_task_pow(&mut self, task_id: impl Into<String>, pow: PowEvidence) {
        self.enqueue(IpcRequest::TaskSubmitPow {
            task_id: task_id.into(),
            pow,
        });
    }

    pub fn bb_get(&mut self, namespace: impl Into<String>, key: impl Into<String>) {
        self.enqueue(IpcRequest::BbGet {
            namespace: namespace.into(),
            key: key.into(),
        });
    }

    pub fn bb_cas_set(
        &mut self,
        namespace: impl Into<String>,
        key: impl Into<String>,
        expected_version: u64,
        value_json: impl Into<String>,
        updated_by: impl Into<String>,
    ) {
        self.enqueue(IpcRequest::BbCasSet {
            namespace: namespace.into(),
            key: key.into(),
            expected_version,
            value_json: value_json.into(),
            updated_by: updated_by.into(),
        });
    }

    pub fn bb_search(
        &mut self,
        project_id: impl Into<String>,
        query: impl Into<String>,
        tier: Option<&str>,
        limit: usize,
    ) {
        self.enqueue(IpcRequest::BbSearch {
            project_id: project_id.into(),
            query: query.into(),
            tier: tier.map(ToString::to_string),
            limit,
        });
    }

    pub fn list_prompts(&mut self) {
        self.enqueue(IpcRequest::PromptList);
    }

    pub fn save_prompt(&mut self, role: impl Into<String>, content: impl Into<String>) {
        self.enqueue(IpcRequest::PromptSave {
            role: role.into(),
            content: content.into(),
        });
    }

    pub fn reset_prompt(&mut self, role: impl Into<String>) {
        self.enqueue(IpcRequest::PromptReset { role: role.into() });
    }

    pub fn export_prompts_zip(&mut self, dest: PathBuf) {
        self.enqueue(IpcRequest::PromptExportZip { dest });
    }

    pub fn import_prompts_zip(&mut self, src: PathBuf) {
        self.enqueue(IpcRequest::PromptImportZip { src });
    }

    pub fn rollback_prompts(&mut self, backup_name: impl Into<String>) {
        self.enqueue(IpcRequest::PromptRollback {
            backup_name: backup_name.into(),
        });
    }

    pub fn probe_quota_now(&mut self) {
        self.enqueue(IpcRequest::QuotaProbeNow);
    }

    pub fn tick_sleepytoken(&mut self, project_id: impl Into<String>) {
        self.enqueue(IpcRequest::SleepytokenTick {
            project_id: project_id.into(),
        });
    }

    pub fn update_config(&mut self, patch: ConfigPatch) {
        self.snapshot.config.apply_patch(patch.clone());
        self.enqueue(IpcRequest::ConfigUpdate(patch));
    }

    pub fn toggle_remote(&mut self, enabled: bool, password: Option<String>) {
        self.enqueue(IpcRequest::RemoteToggle { enabled, password });
    }

    pub fn toggle_locale(&mut self) {
        let next = match self.locale {
            Locale::En => Locale::Zh,
            Locale::Zh => Locale::En,
        };
        self.locale = next;
        self.update_config(ConfigPatch {
            locale: Some(next),
            ..ConfigPatch::default()
        });
    }

    pub fn handle_close_request(&mut self) -> CloseAction {
        if self.keep_daemon_resident_on_close {
            CloseAction::CloseKeepDaemon
        } else {
            self.enqueue(IpcRequest::DaemonStop);
            CloseAction::StopDaemonAndExit
        }
    }

    pub fn stop_daemon_and_quit(&mut self) -> CloseAction {
        self.enqueue(IpcRequest::DaemonStop);
        CloseAction::StopDaemonAndExit
    }
}
