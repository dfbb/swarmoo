use std::collections::VecDeque;
use std::path::PathBuf;

use swarmoo_core::{
    BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, ChatMessage,
    ConfigPatch, EngineKind, InboxCategory, InboxItem, InboxScope, JrpgTheme, Locale, ModelSlot,
    PaseoMode, PowEvidence, Project, ProjectSpec, PromptRecord, SafetyMode, SearchHit, TaskSpec,
    TaskStatus, WorkspaceSnapshot, i18n,
};
use swarmoo_core::IpcRequest;

use crate::assets::BubbleKind;
use crate::jrpg::{BubbleMessage, MapHit};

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
            pending_requests: VecDeque::new(),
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
