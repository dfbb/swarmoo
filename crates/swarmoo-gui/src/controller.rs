use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use swarmoo_core::{
    BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage,
    ConfigPatch, EngineKind, InboxCategory, InboxItem, InboxScope, InboxStatus, IpcEvent,
    IpcRequest, IpcResponse, JrpgTheme, Locale, ModelSlot, PowEvidence, Project, ProjectSpec,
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
    Kanban,
    Inbox,
    Settings,
}

impl NavTab {
    pub const PROJECT_TABS: [Self; 3] = [Self::Bots, Self::Chat, Self::Kanban];
    pub const GLOBAL_TABS: [Self; 2] = [Self::Inbox, Self::Settings];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Projects => "nav.projects",
            Self::Bots => "nav.bots",
            Self::Chat => "nav.chat",
            Self::Kanban => "nav.kanban",
            Self::Inbox => "nav.inbox",
            Self::Settings => "nav.settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSubTab {
    General,
    Prompts,
    Quota,
    Remote,
}

impl SettingsSubTab {
    pub const ALL: [Self; 4] = [Self::General, Self::Prompts, Self::Quota, Self::Remote];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::General => "settings.general",
            Self::Prompts => "nav.prompts",
            Self::Quota => "nav.quota",
            Self::Remote => "nav.remote",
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
    pub template_path: String,
    pub template_repo: String,
    pub bot_nickname: String,
    pub bot_engine: Option<EngineKind>,
    pub bot_role: Option<BotRole>,
    pub bot_slot: Option<ModelSlot>,
    pub bot_bare_profile: bool,
    pub bot_mcp: bool,
    pub bot_show_advanced: bool,
    pub chat_input: String,
    pub channel_input: String,
    pub inbox_note: String,
    pub task_title: String,
    pub pow_cmd: String,
    pub pow_summary: String,
    pub pow_diff: String,
    pub review_findings: String,
    pub bb_subtab: u8,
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
            template_path: String::new(),
            template_repo: String::new(),
            bot_nickname: String::new(),
            bot_engine: None,
            bot_role: None,
            bot_slot: None,
            bot_bare_profile: BotRole::Worker.default_bare_profile(),
            bot_mcp: true,
            bot_show_advanced: false,
            chat_input: String::new(),
            channel_input: String::new(),
            inbox_note: String::new(),
            task_title: String::new(),
            pow_cmd: "cargo test".into(),
            pow_summary: String::new(),
            pow_diff: String::new(),
            review_findings: String::new(),
            bb_subtab: 0,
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
    pub settings_subtab: SettingsSubTab,
    pub selected_project_id: Option<String>,
    pub selected_bot_id: Option<String>,
    pub selected_channel_id: String,
    pub selected_inbox_id: Option<String>,
    pub selected_task_id: Option<String>,
    pub show_scene: bool,
    pub chat_messages: Vec<ChatMessage>,
    pub prompts: Vec<PromptRecord>,
    pub prompt_backups: Vec<String>,
    pub search_hits: Vec<SearchHit>,
    pub bb_entries: Vec<BlackboardEntry>,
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
            settings_subtab: SettingsSubTab::General,
            selected_project_id: None,
            selected_bot_id: None,
            selected_channel_id: "main".into(),
            selected_inbox_id: None,
            selected_task_id: None,
            show_scene: true,
            chat_messages: Vec::new(),
            prompts: Vec::new(),
            prompt_backups: Vec::new(),
            search_hits: Vec::new(),
            bb_entries: Vec::new(),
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
                    let ns = entry.namespace.clone();
                    let key = entry.key.clone();
                    let ver = entry.version;
                    self.last_bb_entry = Some(entry);
                    if matches!(request, IpcRequest::BbCasSet { .. }) {
                        self.status_banner = Some(format!("Saved {ns}/{key} (v{ver})"));
                        self.list_bb(ns);
                    }
                } else {
                    self.last_bb_entry = None;
                    self.status_banner = Some("Key not found in Blackboard".into());
                }
            }
            IpcResponse::BlackboardEntries(entries) => {
                self.bb_entries = entries;
            }
            IpcResponse::SearchHits(hits) => {
                self.status_banner = Some(format!("Found {} search hit(s)", hits.len()));
                self.search_hits = hits;
            }
            IpcResponse::Project(proj) => {
                self.status_banner = Some(format!("Project '{}' ready", proj.name));
                self.selected_project_id = Some(proj.id.clone());
                self.selected_bot_id = None;
                self.drafts.bb_namespace = format!("project:{}", proj.id);
                self.refresh_snapshot();
                self.select_chat_channel("main");
            }
            IpcResponse::Bot(bot) => {
                let verb = if matches!(request, IpcRequest::BotRestart { .. }) {
                    "restarted"
                } else {
                    "spawned"
                };
                self.status_banner = Some(format!("Bot '{}' ({:?}) {verb}", bot.nickname, bot.engine));
                self.selected_bot_id = Some(bot.id.clone());
                self.refresh_snapshot();
                self.enqueue(IpcRequest::PtyAttach {
                    bot_id: bot.id,
                    cols: 100,
                    rows: 30,
                });
            }
            IpcResponse::InboxItem(item) => {
                self.status_banner = Some(format!("Inbox item {:?}: {:?}", item.category, item.status));
                self.refresh_snapshot();
            }
            IpcResponse::Task(task) => {
                self.status_banner = Some(format!("Task '{}' ({:?})", task.title, task.status));
                self.selected_task_id = Some(task.id);
                self.refresh_snapshot();
            }
            IpcResponse::Config(_) => {
                self.status_banner = Some("Configuration saved".into());
                self.refresh_snapshot();
            }
            IpcResponse::RemoteStatus(st) => {
                self.status_banner = Some(if st.enabled {
                    format!(
                        "Remote access enabled ({})",
                        st.lan_url.as_deref().unwrap_or("listening")
                    )
                } else {
                    "Remote access disabled".into()
                });
                self.refresh_snapshot();
            }
            IpcResponse::Quota(q) => {
                self.status_banner = Some(format!("Quota probed ({} window(s))", q.windows.len()));
                self.refresh_snapshot();
            }
            IpcResponse::Sleepytoken(res) => {
                self.status_banner = Some(if res.ran {
                    format!(
                        "Sleepytoken dispatched: {}",
                        res.candidate_text.as_deref().unwrap_or("task")
                    )
                } else {
                    format!(
                        "Sleepytoken skipped: {}",
                        res.reason.as_deref().unwrap_or("no eligible quota")
                    )
                });
                self.refresh_snapshot();
            }
            IpcResponse::Ack { message } => {
                if matches!(
                    request,
                    IpcRequest::BotTeardown { .. }
                        | IpcRequest::BotDelete { .. }
                        | IpcRequest::ProjectDelete { .. }
                ) {
                    if let IpcRequest::BotDelete { ref bot_id } = request
                        && self.selected_bot_id.as_deref() == Some(bot_id.as_str())
                    {
                        self.selected_bot_id = None;
                    }
                    if let IpcRequest::ProjectDelete { ref project_id } = request
                        && self.selected_project_id.as_deref() == Some(project_id.as_str())
                    {
                        self.selected_project_id = None;
                        self.selected_bot_id = None;
                    }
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
                    self.status_banner = Some(message);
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
        let prev_project = self.selected_project_id.clone();
        if self
            .selected_project_id
            .as_deref()
            .is_none_or(|pid| !snapshot.projects.iter().any(|p| p.id == pid))
        {
            self.selected_project_id = snapshot.projects.first().map(|p| p.id.clone());
        }
        let active_pid = self.selected_project_id.clone();
        let project_changed = active_pid != prev_project;
        if let Some(pid) = &active_pid
            && (project_changed || self.drafts.bb_namespace == "project:default")
        {
            self.drafts.bb_namespace = format!("project:{pid}");
        }
        let selected_valid = self.selected_bot_id.as_deref().is_some_and(|bid| {
            snapshot.bots.iter().any(|b| {
                b.id == bid && active_pid.as_deref().is_none_or(|pid| b.project_id == pid)
            })
        });
        if !selected_valid {
            self.selected_bot_id = snapshot
                .bots
                .iter()
                .find(|b| active_pid.as_deref().is_none_or(|pid| b.project_id == pid))
                .map(|b| b.id.clone());
            if let Some(bot_id) = self.selected_bot_id.clone() {
                self.enqueue(IpcRequest::PtyAttach {
                    bot_id,
                    cols: 100,
                    rows: 30,
                });
            }
        }
        if project_changed
            && let Some(pid) = active_pid
        {
            self.enqueue(IpcRequest::ChatList {
                project_id: pid.clone(),
                channel_id: self.selected_channel_id.clone(),
                limit: 200,
            });
            self.enqueue(IpcRequest::BbList {
                namespace: format!("project:{pid}"),
            });
        }
        self.snapshot = snapshot;
    }

    pub fn select_project(&mut self, project_id: String) {
        if self.selected_project_id.as_deref() == Some(project_id.as_str()) {
            return;
        }
        self.selected_project_id = Some(project_id.clone());
        self.selected_channel_id = "main".into();
        self.drafts.bb_namespace = format!("project:{project_id}");
        self.selected_bot_id = self
            .snapshot
            .bots
            .iter()
            .find(|b| b.project_id == project_id)
            .map(|b| b.id.clone());
        if let Some(bot_id) = self.selected_bot_id.clone() {
            self.enqueue(IpcRequest::PtyAttach {
                bot_id,
                cols: 100,
                rows: 30,
            });
        }
        self.enqueue(IpcRequest::ChatList {
            project_id: project_id.clone(),
            channel_id: "main".into(),
            limit: 200,
        });
        self.enqueue(IpcRequest::BbList {
            namespace: format!("project:{project_id}"),
        });
    }

    pub fn on_tab_selected(&mut self, tab: NavTab) {
        self.active_tab = tab;
        match tab {
            NavTab::Chat => {
                if let Some(pid) = self.active_project().map(|p| p.id.clone()) {
                    self.enqueue(IpcRequest::ChatList {
                        project_id: pid,
                        channel_id: self.selected_channel_id.clone(),
                        limit: 200,
                    });
                }
            }
            NavTab::Settings => {
                if self.settings_subtab == SettingsSubTab::Prompts && self.prompts.is_empty() {
                    self.list_prompts();
                }
            }
            NavTab::Kanban => {
                let ns = self.drafts.bb_namespace.clone();
                if !ns.is_empty() {
                    self.list_bb(ns);
                }
            }
            _ => {}
        }
    }

    pub fn on_settings_subtab(&mut self, sub: SettingsSubTab) {
        self.settings_subtab = sub;
        if sub == SettingsSubTab::Prompts && self.prompts.is_empty() {
            self.list_prompts();
        }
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
        let active_pid = self.active_project().map(|p| p.id.as_str());
        let mut out = Vec::new();
        for item in self
            .visible_user_inbox()
            .into_iter()
            .filter(|item| {
                item.status == InboxStatus::Pending
                    && active_pid.is_none_or(|pid| {
                        item.project_id.as_deref().is_none_or(|ip| ip == pid)
                    })
            })
            .take(3)
        {
            let kind = match item.category {
                InboxCategory::Approval | InboxCategory::Decision => BubbleKind::Approval,
                InboxCategory::Blocker => BubbleKind::Blocker,
                InboxCategory::Deliverable => BubbleKind::Deliverable,
                _ => BubbleKind::Chat,
            };
            let payload_bot_id = serde_json::from_str::<serde_json::Value>(&item.payload_json)
                .ok()
                .and_then(|v| v.get("bot_id").and_then(|b| b.as_str()).map(String::from));
            out.push(BubbleMessage {
                id: item.id.clone(),
                kind,
                from_bot_id: item.target_bot_id.clone().or(payload_bot_id),
                to_bot_id: None,
                label: format!("{:?}", item.category),
            });
        }
        let mut seen_senders: Vec<&str> = Vec::new();
        for msg in self
            .chat_messages
            .iter()
            .rev()
            .filter(|m| active_pid.is_none_or(|pid| m.project_id == pid))
        {
            if seen_senders.contains(&msg.sender_bot_id.as_str()) {
                continue;
            }
            seen_senders.push(msg.sender_bot_id.as_str());
            out.push(BubbleMessage {
                id: msg.id.clone(),
                kind: BubbleKind::Chat,
                from_bot_id: Some(msg.sender_bot_id.clone()),
                to_bot_id: None,
                label: msg.content.chars().take(20).collect(),
            });
            if seen_senders.len() >= 3 {
                break;
            }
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
        let bots = self.active_project_bots();
        let start = bots.len() % pool.len();
        for offset in 0..pool.len() {
            let name = pool[(start + offset) % pool.len()];
            if !bots
                .iter()
                .any(|b| b.nickname.eq_ignore_ascii_case(name))
            {
                return name;
            }
        }
        pool[start]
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
        let nickname = {
            let trimmed = self.drafts.bot_nickname.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        self.drafts.bot_nickname.clear();
        self.spawn_bot(BotSpawnSpec {
            id: None,
            project_id: project_id.into(),
            nickname,
            avatar_id: None,
            engine,
            role,
            model_slot: slot,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: self.drafts.bot_mcp,
            bare_profile: self.drafts.bot_bare_profile,
            worktree_slug: None,
            branch: None,
        });
    }

    pub fn restart_bot(&mut self, bot_id: impl Into<String>) {
        self.enqueue(IpcRequest::BotRestart {
            bot_id: bot_id.into(),
        });
    }

    pub fn teardown_bot(&mut self, bot_id: impl Into<String>) {
        self.enqueue(IpcRequest::BotTeardown {
            bot_id: bot_id.into(),
        });
    }

    pub fn delete_bot(&mut self, bot_id: impl Into<String>) {
        self.enqueue(IpcRequest::BotDelete {
            bot_id: bot_id.into(),
        });
    }

    pub fn delete_project(&mut self, project_id: impl Into<String>) {
        self.enqueue(IpcRequest::ProjectDelete {
            project_id: project_id.into(),
        });
    }

    pub fn list_bb(&mut self, namespace: impl Into<String>) {
        self.enqueue(IpcRequest::BbList {
            namespace: namespace.into(),
        });
    }

    pub fn submit_review(&mut self, task_id: impl Into<String>, approved: bool, findings: impl Into<String>) {
        self.enqueue(IpcRequest::TaskReviewVerdict {
            task_id: task_id.into(),
            approved,
            findings: findings.into(),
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
