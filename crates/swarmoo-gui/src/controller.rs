use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use swarmoo_core::{
    AssetLayer, AuditLayer, BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState,
    BudgetTopUp, CapabilityAsset, CapabilityBinding, CapabilityKind, CapabilityPreviewResult,
    CapabilitySummary, CapabilityVersionRecord, ChatMessage, ConfigPatch, EngineKind,
    FindingAdjudication, GenerationHandoff, InboxCategory, InboxItem, InboxScope, InboxStatus,
    IpcEvent, IpcRequest, IpcResponse, JrpgTheme, Locale, MergePolicy, MilestoneStatus, ModelSlot,
    OrchestrationRunDetail, OrchestrationRunStatus, OrchestrationRunSummary,
    OrchestrationStartSpec, OrchestrationStrategyInput, PRIORITY_HUMAN, PowEvidence, Project,
    ProjectSpec, ReviewFinding, RiskLane, SafetyMode, SearchHit, SkillActivationMode,
    SwarmBusKind, SwarmBusMessage, TaskExecutionMode, TaskSpec, TaskStatus, VersionPin,
    WorkerRunRecord, WorkspaceSnapshot, i18n,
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
    Capabilities,
    Quota,
    Remote,
}

impl SettingsSubTab {
    pub const ALL: [Self; 4] = [Self::General, Self::Capabilities, Self::Quota, Self::Remote];

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::General => "settings.general",
            Self::Capabilities => "nav.capabilities",
            Self::Quota => "nav.quota",
            Self::Remote => "nav.remote",
        }
    }

    pub fn label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Capabilities, Locale::En) => "Capabilities",
            (Self::Capabilities, Locale::Zh) => "能力库",
            _ => i18n::t(locale, self.i18n_key()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CapabilitiesSubTab {
    #[default]
    Skills,
    Prompts,
    Scenarios,
}

impl CapabilitiesSubTab {
    pub const ALL: [Self; 3] = [Self::Skills, Self::Prompts, Self::Scenarios];

    pub const fn kind(self) -> CapabilityKind {
        match self {
            Self::Skills => CapabilityKind::Skill,
            Self::Prompts => CapabilityKind::Prompt,
            Self::Scenarios => CapabilityKind::Scenario,
        }
    }

    pub const fn label(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Skills, Locale::En) => "Skills",
            (Self::Skills, Locale::Zh) => "技能",
            (Self::Prompts, Locale::En) => "Prompts",
            (Self::Prompts, Locale::Zh) => "提示词",
            (Self::Scenarios, Locale::En) => "Scenarios",
            (Self::Scenarios, Locale::Zh) => "场景模板",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BindingScopeKind {
    Global,
    #[default]
    Project,
    Role,
}

/// Returns true for Inbox items that can be safely reopened via `InboxReopen` (Undo).
pub fn is_reversible_inbox_item(item: &InboxItem) -> bool {
    if item.category == InboxCategory::Approval {
        return false;
    }
    let is_race_confirm = serde_json::from_str::<serde_json::Value>(&item.payload_json)
        .ok()
        .and_then(|v| {
            v.get("kind")
                .and_then(serde_json::Value::as_str)
                .map(|s| s == "single_engine_race_confirm")
        })
        .unwrap_or(false);
    !is_race_confirm
}

fn humanized_inbox_resolve_toast(locale: Locale, category: InboxCategory, approved: bool) -> String {
    match (locale, category, approved) {
        (Locale::En, InboxCategory::Blocker, _) => i18n::t(locale, "inbox.blocker_dismissed").into(),
        (Locale::Zh, InboxCategory::Blocker, _) => i18n::t(locale, "inbox.blocker_dismissed").into(),
        (Locale::En, InboxCategory::Decision, _) => "Decision recorded".into(),
        (Locale::Zh, InboxCategory::Decision, _) => "决策已记录".into(),
        (Locale::En, InboxCategory::Deliverable, true) => "Deliverable accepted".into(),
        (Locale::Zh, InboxCategory::Deliverable, true) => "交付已验收".into(),
        (Locale::En, InboxCategory::Deliverable, false) => "Changes requested".into(),
        (Locale::Zh, InboxCategory::Deliverable, false) => "已退回修改".into(),
        (Locale::En, InboxCategory::Approval, true) => "Approval granted".into(),
        (Locale::Zh, InboxCategory::Approval, true) => "已批准执行".into(),
        (Locale::En, InboxCategory::Approval, false) => "Approval denied".into(),
        (Locale::Zh, InboxCategory::Approval, false) => "已驳回请求".into(),
        (Locale::En, _, true) => "Item resolved".into(),
        (Locale::Zh, _, true) => "事项已处理".into(),
        (Locale::En, _, false) => "Item rejected".into(),
        (Locale::Zh, _, false) => "事项已驳回".into(),
    }
}

fn humanized_binding_toast(locale: Locale, binding: &CapabilityBinding) -> String {
    let target = binding
        .skill_ops
        .last()
        .map(|s| s.skill_id.as_str())
        .or_else(|| binding.scenarios.last().map(String::as_str))
        .or(binding.prompt_override.as_deref());
    match (locale, target) {
        (Locale::Zh, Some(name)) => format!("已绑定 {name}"),
        (Locale::En, Some(name)) => format!("Bound {name}"),
        (Locale::Zh, None) => "已更新能力绑定".into(),
        (Locale::En, None) => "Updated bindings".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    CloseKeepDaemon,
    StopDaemonAndExit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Success,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToastMessage {
    pub level: ToastLevel,
    pub text: String,
    pub created_at_secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTarget {
    ProjectRepoPath,
    TaskTitle,
    PaletteInput,
    ChatInput,
    BotNickname,
}

/// Natural alphanumeric comparison key so `project-2` sorts before `project-10`.
pub fn natural_sort_key(s: &str) -> Vec<(u8, u64, String)> {
    let mut parts = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut num_str = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    num_str.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            let n = num_str.parse::<u64>().unwrap_or(u64::MAX);
            parts.push((1, n, String::new()));
        } else {
            let mut text = String::new();
            while let Some(&ch) = chars.peek() {
                if !ch.is_ascii_digit() {
                    text.extend(ch.to_lowercase());
                    chars.next();
                } else {
                    break;
                }
            }
            parts.push((0, 0, text));
        }
    }
    parts
}

/// Derives a clean default project name from a typed or browsed filesystem path.
pub fn infer_project_name_from_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    std::path::Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

#[derive(Debug, Default)]
pub struct KanbanColumns<'a> {
    pub pending: Vec<&'a BlackboardTask>,
    pub in_progress: Vec<&'a BlackboardTask>,
    pub ratcheting: Vec<&'a BlackboardTask>,
    pub ready_for_review: Vec<&'a BlackboardTask>,
    pub reviewing: Vec<&'a BlackboardTask>,
    pub rework: Vec<&'a BlackboardTask>,
    pub race_judging: Vec<&'a BlackboardTask>,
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
    pub proj_spawn_admin: bool,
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
    pub task_description: String,
    pub task_lane: RiskLane,
    pub task_execution_mode: TaskExecutionMode,
    pub task_scope: String,
    pub task_write_allowlist: String,
    pub task_spec_key: String,
    pub task_deps: String,
    pub task_scenarios: String,
    pub pow_cmd: String,
    pub pow_summary: String,
    pub pow_diff: String,
    pub review_findings: String,
    pub review_blocker_file: String,
    pub review_blocker_line: String,
    pub adjudication_note: String,
    pub bb_subtab: u8,
    pub bb_namespace: String,
    pub bb_key: String,
    pub bb_version: String,
    pub bb_value: String,
    pub bb_search_query: String,
    pub cap_query: String,
    pub cap_layer_filter: Option<AssetLayer>,
    pub cap_selected_id: String,
    pub cap_selected_layer: AssetLayer,
    pub cap_editor_content: String,
    pub cap_save_note: String,
    pub cap_import_dir: String,
    pub cap_skill_file_tab: u8,
    pub cap_rollback_version: String,
    pub bind_prompt_override: String,
    pub bind_scenario_input: String,
    pub bind_skill_id: String,
    pub bind_skill_mode: SkillActivationMode,
    pub bind_skill_version: String,
    pub remote_password: String,
    pub api_base_url: String,
    pub api_model: String,
    pub api_key_env: String,
    pub hook_cmd: String,
    pub hook_args: String,
    pub hook_pct: String,
    pub hook_window: String,
    pub hook_cooldown: String,
    // Orchestration Runs composer, controls & Swarm Bus drafts
    pub orch_show_new_run: bool,
    pub orch_objective: String,
    pub orch_strategy: OrchestrationStrategyInput,
    pub orch_criteria_text: String,
    pub orch_constraints: String,
    pub orch_protected_paths: String,
    pub orch_write_allowlist: String,
    pub orch_allow_test_mod: bool,
    pub orch_auto_decompose: bool,
    pub orch_require_plan_approval: bool,
    pub orch_explore_candidates: String,
    pub orch_max_rounds: String,
    pub orch_max_generations: String,
    pub orch_max_parallel: String,
    pub orch_max_audit_attempts: String,
    pub orch_merge_policy: MergePolicy,
    pub orch_max_total_tokens: String,
    pub orch_max_total_wall_clock_secs: String,
    pub orch_steering_note: String,
    pub orch_add_constraint: String,
    pub orch_topup_rounds: String,
    pub orch_topup_generations: String,
    pub orch_topup_audit_attempts: String,
    pub orch_topup_tokens: String,
    pub orch_bus_channel_filter: String,
    pub orch_bus_post_channel: String,
    pub orch_bus_post_kind: SwarmBusKind,
    pub orch_bus_post_mentions: String,
    pub orch_bus_post_content: String,
    pub orch_bus_reply_to: String,
    pub orch_adjudication_note: String,
}

impl Default for FormDrafts {
    fn default() -> Self {
        Self {
            proj_name: String::new(),
            proj_repo: String::new(),
            proj_theme: None,
            proj_safety: None,
            proj_spawn_admin: false,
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
            task_description: String::new(),
            task_lane: RiskLane::Standard,
            task_execution_mode: TaskExecutionMode::Single,
            task_scope: String::new(),
            task_write_allowlist: String::new(),
            task_spec_key: String::new(),
            task_deps: String::new(),
            task_scenarios: String::new(),
            pow_cmd: "cargo test".into(),
            pow_summary: String::new(),
            pow_diff: String::new(),
            review_findings: String::new(),
            review_blocker_file: String::new(),
            review_blocker_line: "1".into(),
            adjudication_note: String::new(),
            bb_subtab: 0,
            bb_namespace: "project:default".into(),
            bb_key: String::new(),
            bb_version: "0".into(),
            bb_value: "{}".into(),
            bb_search_query: String::new(),
            cap_query: String::new(),
            cap_layer_filter: None,
            cap_selected_id: String::new(),
            cap_selected_layer: AssetLayer::Global,
            cap_editor_content: String::new(),
            cap_save_note: String::new(),
            cap_import_dir: String::new(),
            cap_skill_file_tab: 0,
            cap_rollback_version: String::new(),
            bind_prompt_override: String::new(),
            bind_scenario_input: String::new(),
            bind_skill_id: String::new(),
            bind_skill_mode: SkillActivationMode::OnDemand,
            bind_skill_version: String::new(),
            remote_password: String::new(),
            api_base_url: String::new(),
            api_model: String::new(),
            api_key_env: String::new(),
            hook_cmd: String::new(),
            hook_args: String::new(),
            hook_pct: "10".into(),
            hook_window: "5h".into(),
            hook_cooldown: "300".into(),
            orch_show_new_run: false,
            orch_objective: String::new(),
            orch_strategy: OrchestrationStrategyInput::Teamwork,
            orch_criteria_text: "clean_git".into(),
            orch_constraints: String::new(),
            orch_protected_paths: String::new(),
            orch_write_allowlist: String::new(),
            orch_allow_test_mod: false,
            orch_auto_decompose: true,
            orch_require_plan_approval: false,
            orch_explore_candidates: "1".into(),
            orch_max_rounds: "4".into(),
            orch_max_generations: "20".into(),
            orch_max_parallel: "4".into(),
            orch_max_audit_attempts: "3".into(),
            orch_merge_policy: MergePolicy::KeepBranch,
            orch_max_total_tokens: String::new(),
            orch_max_total_wall_clock_secs: String::new(),
            orch_steering_note: String::new(),
            orch_add_constraint: String::new(),
            orch_topup_rounds: String::new(),
            orch_topup_generations: String::new(),
            orch_topup_audit_attempts: String::new(),
            orch_topup_tokens: String::new(),
            orch_bus_channel_filter: String::new(),
            orch_bus_post_channel: "general".into(),
            orch_bus_post_kind: SwarmBusKind::Progress,
            orch_bus_post_mentions: String::new(),
            orch_bus_post_content: String::new(),
            orch_bus_reply_to: String::new(),
            orch_adjudication_note: String::new(),
        }
    }
}

pub struct GuiController {
    pub snapshot: WorkspaceSnapshot,
    pub locale: Locale,
    pub active_tab: NavTab,
    pub settings_subtab: SettingsSubTab,
    pub capabilities_subtab: CapabilitiesSubTab,
    pub selected_project_id: Option<String>,
    pub selected_bot_id: Option<String>,
    pub selected_channel_id: String,
    pub selected_inbox_id: Option<String>,
    pub inbox_cursor: usize,
    pub last_resolved_inbox_id: Option<String>,
    pub sidebar_collapsed: bool,
    pub sidebar_project_filter: String,
    pub show_new_project_form: bool,
    pub scroll_to_cap_id: Option<String>,
    pub cap_bind_scope_kind: BindingScopeKind,
    pub cap_bind_role: BotRole,
    pub cap_bind_scenario_id: String,
    pub cap_bind_prompt_id: String,
    pub preview_role: BotRole,
    pub preview_lane: RiskLane,
    pub selected_task_id: Option<String>,
    pub attached_run_id: Option<String>,
    pub kanban_lane_filter: Option<RiskLane>,
    pub selected_orchestration_id: Option<String>,
    pub selected_orchestration: Option<OrchestrationRunDetail>,
    pub runs_detail_tab: u8,
    pub orchestration_handoffs: HashMap<String, Vec<GenerationHandoff>>,
    pub selected_handoff_id: Option<String>,
    pub orchestration_bus: HashMap<String, Vec<SwarmBusMessage>>,
    pub orchestration_worker_runs: HashMap<String, Vec<WorkerRunRecord>>,
    pub show_scene: bool,
    pub chat_messages: Vec<ChatMessage>,
    pub capabilities: Vec<CapabilitySummary>,
    pub selected_capability: Option<CapabilityAsset>,
    pub capability_versions: Vec<CapabilityVersionRecord>,
    pub capability_bindings: Vec<CapabilityBinding>,
    pub capability_preview: Option<CapabilityPreviewResult>,
    pub show_preview_modal: bool,
    pub selected_skill_file: Option<(String, String, String)>,
    pub search_hits: Vec<SearchHit>,
    pub bb_entries: Vec<BlackboardEntry>,
    pub last_bb_entry: Option<BlackboardEntry>,
    pub keep_daemon_resident_on_close: bool,
    pub status_banner: Option<String>,
    pub toast: Option<ToastMessage>,
    pub now_secs: f64,
    pub connection_status: String,
    pub anim_tick: u64,
    pub show_palette: bool,
    pub palette_query: String,
    pub palette_index: usize,
    pub show_shortcuts_modal: bool,
    pub show_quit_confirm: bool,
    pub confirm_delete_key: Option<String>,
    pub focus_next: Option<FocusTarget>,
    pub proj_name_manually_edited: bool,
    pub navigate_after_project_create: Option<NavTab>,
    pub per_item_inbox_notes: HashMap<String, String>,
    pub task_search_query: String,
    pub chat_channel_query: String,
    pub cap_editor_dirty: bool,
    pub cap_import_open: bool,
    pub cap_compact_bindings_open: bool,
    pub inbox_active_project_only: bool,
    pub drafts: FormDrafts,
    pub terminals: HashMap<String, TerminalCanvasState>,
    pub worker_terminals: HashMap<String, TerminalCanvasState>,
    pending_requests: VecDeque<IpcRequest>,
    optimistic_seq: u64,
    inbox_rollbacks: HashMap<String, (InboxStatus, Option<String>)>,
    chat_rollbacks: VecDeque<String>,
    binding_rollbacks: HashMap<String, Option<CapabilityBinding>>,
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
            capabilities_subtab: CapabilitiesSubTab::Skills,
            selected_project_id: None,
            selected_bot_id: None,
            selected_channel_id: "main".into(),
            selected_inbox_id: None,
            inbox_cursor: 0,
            last_resolved_inbox_id: None,
            sidebar_collapsed: false,
            sidebar_project_filter: String::new(),
            show_new_project_form: false,
            scroll_to_cap_id: None,
            cap_bind_scope_kind: BindingScopeKind::Project,
            cap_bind_role: BotRole::Worker,
            cap_bind_scenario_id: String::new(),
            cap_bind_prompt_id: String::new(),
            preview_role: BotRole::Worker,
            preview_lane: RiskLane::Standard,
            selected_task_id: None,
            attached_run_id: None,
            kanban_lane_filter: None,
            selected_orchestration_id: None,
            selected_orchestration: None,
            runs_detail_tab: 0,
            orchestration_handoffs: HashMap::new(),
            selected_handoff_id: None,
            orchestration_bus: HashMap::new(),
            orchestration_worker_runs: HashMap::new(),
            show_scene: true,
            chat_messages: Vec::new(),
            capabilities: Vec::new(),
            selected_capability: None,
            capability_versions: Vec::new(),
            capability_bindings: Vec::new(),
            capability_preview: None,
            show_preview_modal: false,
            selected_skill_file: None,
            search_hits: Vec::new(),
            bb_entries: Vec::new(),
            last_bb_entry: None,
            keep_daemon_resident_on_close: true,
            status_banner: None,
            toast: None,
            now_secs: 0.0,
            connection_status: "connecting".into(),
            anim_tick: 0,
            show_palette: false,
            palette_query: String::new(),
            palette_index: 0,
            show_shortcuts_modal: false,
            show_quit_confirm: false,
            confirm_delete_key: None,
            focus_next: Some(FocusTarget::ProjectRepoPath),
            proj_name_manually_edited: false,
            navigate_after_project_create: None,
            per_item_inbox_notes: HashMap::new(),
            task_search_query: String::new(),
            chat_channel_query: String::new(),
            cap_editor_dirty: false,
            cap_import_open: false,
            cap_compact_bindings_open: false,
            inbox_active_project_only: false,
            drafts: FormDrafts::default(),
            terminals: HashMap::new(),
            worker_terminals: HashMap::new(),
            pending_requests: VecDeque::new(),
            optimistic_seq: 0,
            inbox_rollbacks: HashMap::new(),
            chat_rollbacks: VecDeque::new(),
            binding_rollbacks: HashMap::new(),
        }
    }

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
            IpcEvent::TaskUpdated(task) => {
                if let Some(existing) = self.snapshot.tasks.iter_mut().find(|t| t.id == task.id) {
                    *existing = task.clone();
                } else {
                    self.snapshot.tasks.push(task.clone());
                }
            }
            IpcEvent::WorkerRunUpdated(run) => {
                if let Some(existing) = self
                    .snapshot
                    .active_runs
                    .iter_mut()
                    .find(|r| r.id == run.id)
                {
                    *existing = run.clone();
                } else {
                    self.snapshot.active_runs.push(run.clone());
                }
            }
            IpcEvent::WorkerSnapshot {
                run_id, cols, rows, ..
            } => {
                self.worker_terminals
                    .entry(run_id.clone())
                    .or_insert_with(|| {
                        TerminalCanvasState::new(*cols, *rows, DEFAULT_MAX_SCROLLBACK)
                    })
                    .apply_event(&ev);
            }
            IpcEvent::WorkerOutput { run_id, .. } => {
                self.worker_terminals
                    .entry(run_id.clone())
                    .or_insert_with(|| TerminalCanvasState::new(100, 28, DEFAULT_MAX_SCROLLBACK))
                    .apply_event(&ev);
            }
            IpcEvent::SchedulerNotice { code, message, .. } => {
                self.push_toast(ToastLevel::Info, format!("{code}: {message}"));
            }
            IpcEvent::OrchestrationUpdated(summary) => {
                self.upsert_orchestration_summary(summary.clone());
                if let Some(detail) = self.selected_orchestration.as_mut()
                    && detail.summary.id == summary.id
                {
                    detail.summary = summary.clone();
                }
            }
            IpcEvent::OrchestrationMilestoneUpdated { run_id, milestone } => {
                if let Some(detail) = self.selected_orchestration.as_mut()
                    && detail.summary.id == *run_id
                {
                    if let Some(existing) = detail
                        .milestones
                        .iter_mut()
                        .find(|m| m.id == milestone.id)
                    {
                        *existing = milestone.clone();
                    } else {
                        detail.milestones.push(milestone.clone());
                        detail
                            .milestones
                            .sort_by(|a, b| (a.seq_order, &a.id).cmp(&(b.seq_order, &b.id)));
                    }
                    let done = detail
                        .milestones
                        .iter()
                        .filter(|m| m.status == MilestoneStatus::Completed)
                        .count() as u32;
                    let total = detail.milestones.len() as u32;
                    detail.summary.milestones_completed = done;
                    detail.summary.milestones_total = total;
                    if let Some(sum) = self
                        .snapshot
                        .orchestrations
                        .iter_mut()
                        .find(|s| s.id == *run_id)
                    {
                        sum.milestones_completed = done;
                        sum.milestones_total = total;
                    }
                }
            }
            IpcEvent::OrchestrationGenerationRotated {
                run_id,
                generation,
                handoff_id,
                ..
            } => {
                if let Some(sum) = self
                    .snapshot
                    .orchestrations
                    .iter_mut()
                    .find(|s| s.id == *run_id)
                {
                    sum.current_generation = *generation;
                }
                if let Some(detail) = self.selected_orchestration.as_mut()
                    && detail.summary.id == *run_id
                {
                    detail.summary.current_generation = *generation;
                }
                if self.selected_orchestration_id.as_deref() == Some(run_id.as_str()) {
                    self.get_orchestration_handoff(
                        run_id.clone(),
                        Some(*generation),
                        Some(handoff_id.clone()),
                    );
                }
            }
            IpcEvent::OrchestrationAuditRecorded { run_id, .. } => {
                if self.selected_orchestration_id.as_deref() == Some(run_id.as_str()) {
                    self.enqueue(IpcRequest::OrchestrationGet {
                        run_id: run_id.clone(),
                    });
                }
            }
            IpcEvent::SwarmBusMessageAdded(msg) => {
                self.push_bus_message(msg.clone());
            }
            IpcEvent::WorkspaceChanged => {
                self.refresh_snapshot();
                self.list_capabilities();
                self.list_capability_bindings();
            }
        }
    }

    pub fn apply_response(&mut self, request: IpcRequest, response: IpcResponse) {
        match response {
            IpcResponse::Snapshot(snap) => {
                self.apply_snapshot(snap);
            }
            IpcResponse::ChatMessages(msgs) => {
                self.chat_messages = msgs;
            }
            IpcResponse::ChatMessage(msg) => {
                if let Some(opt_id) = self.chat_rollbacks.pop_front() {
                    if let Some(slot) = self.chat_messages.iter_mut().find(|m| m.id == opt_id) {
                        *slot = msg;
                    }
                }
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
            IpcResponse::Capabilities(list) => {
                self.capabilities = list;
            }
            IpcResponse::Capability(asset) => {
                let (kind, id, layer, content) = match &asset {
                    CapabilityAsset::Prompt(p) => (
                        CapabilityKind::Prompt,
                        p.id.clone(),
                        p.layer,
                        p.raw_markdown.clone(),
                    ),
                    CapabilityAsset::Skill(s) => (
                        CapabilityKind::Skill,
                        s.id.clone(),
                        s.layer,
                        s.raw_markdown.clone(),
                    ),
                    CapabilityAsset::Scenario(sc) => {
                        let yaml = serde_yaml::to_string(sc)
                            .or_else(|_| serde_json::to_string_pretty(sc))
                            .unwrap_or_default();
                        (CapabilityKind::Scenario, sc.id.clone(), sc.layer, yaml)
                    }
                };
                self.drafts.cap_selected_id = id.clone();
                if matches!(layer, AssetLayer::Global | AssetLayer::Project) {
                    self.drafts.cap_selected_layer = layer;
                }
                self.drafts.cap_editor_content = content;
                self.selected_capability = Some(asset);
                if matches!(request, IpcRequest::CapabilitySave { .. }) {
                    self.cap_editor_dirty = false;
                    self.push_toast(ToastLevel::Success, format!("Saved {kind:?} '{id}'"));
                    self.list_capabilities();
                    self.list_capability_versions(kind, id, self.drafts.cap_selected_layer);
                } else if matches!(request, IpcRequest::CapabilityRollback { .. }) {
                    self.cap_editor_dirty = false;
                    self.push_toast(ToastLevel::Success, format!("Rolled back {kind:?} '{id}'"));
                    self.list_capabilities();
                    self.list_capability_versions(kind, id, self.drafts.cap_selected_layer);
                }
            }
            IpcResponse::CapabilityVersions(versions) => {
                self.capability_versions = versions;
            }
            IpcResponse::SkillImported(report) => {
                let id = report.asset.id.clone();
                let has_scripts = !report.batch_script_hashes.is_empty()
                    || report.scripts_tree_sha256.is_some();
                let trust_note = if has_scripts {
                    " (scripts untrusted until approved)"
                } else {
                    ""
                };
                self.drafts.cap_selected_id = id.clone();
                self.drafts.cap_editor_content = report.asset.raw_markdown.clone();
                self.drafts.cap_import_dir.clear();
                self.cap_import_open = false;
                self.scroll_to_cap_id = Some(id.clone());
                self.selected_capability = Some(CapabilityAsset::Skill(report.asset));
                self.cap_editor_dirty = false;
                let msg = if report.imported_ids.len() > 1 {
                    format!(
                        "Imported {} skill(s): {}{trust_note}",
                        report.imported_ids.len(),
                        report.imported_ids.join(", ")
                    )
                } else {
                    format!("Imported skill '{id}'{trust_note}")
                };
                self.push_toast(ToastLevel::Success, msg);
                self.list_capabilities();
            }
            IpcResponse::SkillFile {
                skill_id,
                subpath,
                content,
            } => {
                self.selected_skill_file = Some((skill_id, subpath, content));
            }
            IpcResponse::SkillsForContext(_) => {}
            IpcResponse::CapabilityBindings(bindings) => {
                self.capability_bindings = bindings;
            }
            IpcResponse::CapabilityBinding(binding) => {
                let had_optimistic = self.binding_rollbacks.remove(&binding.id).is_some();
                if let Some(existing) = self
                    .capability_bindings
                    .iter_mut()
                    .find(|b| b.id == binding.id)
                {
                    *existing = binding.clone();
                } else {
                    self.capability_bindings.push(binding.clone());
                }
                if !had_optimistic {
                    self.push_toast(
                        ToastLevel::Success,
                        humanized_binding_toast(self.locale, &binding),
                    );
                }
                self.list_capability_bindings();
            }
            IpcResponse::CapabilityPreview(preview) => {
                self.capability_preview = Some(preview);
                self.show_preview_modal = true;
            }
            IpcResponse::Tasks(tasks) => {
                self.snapshot.tasks = tasks;
            }
            IpcResponse::RatchetResults(results) => {
                let failed = results
                    .iter()
                    .filter(|r| r.exit_code != 0 || r.timed_out)
                    .count();
                self.push_toast(
                    if failed > 0 {
                        ToastLevel::Warning
                    } else {
                        ToastLevel::Success
                    },
                    format!(
                        "Ratchets finished: {} passed, {} failed",
                        results.len().saturating_sub(failed),
                        failed
                    ),
                );
                self.refresh_snapshot();
            }
            IpcResponse::WorkerRuns(runs) => {
                if let IpcRequest::WorkerRunList {
                    orchestration_run_id: Some(ref oid),
                    ..
                } = request
                {
                    self.orchestration_worker_runs.insert(oid.clone(), runs);
                } else {
                    self.snapshot.active_runs = runs;
                }
            }
            IpcResponse::WorkerRun(run) => {
                self.push_toast(
                    ToastLevel::Info,
                    format!("Worker run '{}' ({:?})", run.id, run.status),
                );
                if let Some(existing) = self
                    .snapshot
                    .active_runs
                    .iter_mut()
                    .find(|r| r.id == run.id)
                {
                    *existing = run;
                } else {
                    self.snapshot.active_runs.push(run);
                }
            }
            IpcResponse::ScopeLeases(leases) => {
                self.snapshot.scope_leases = leases;
            }
            IpcResponse::BackupResult { backup } => {
                self.push_toast(ToastLevel::Success, format!("ok: backup={backup}"));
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
                        self.push_toast(ToastLevel::Success, format!("Saved {ns}/{key} (v{ver})"));
                        self.list_bb(ns);
                    }
                } else {
                    self.last_bb_entry = None;
                    self.push_toast(ToastLevel::Warning, "Key not found in Blackboard");
                }
            }
            IpcResponse::BlackboardEntries(entries) => {
                self.bb_entries = entries;
            }
            IpcResponse::SearchHits(hits) => {
                self.push_toast(
                    ToastLevel::Info,
                    format!("Found {} search hit(s)", hits.len()),
                );
                self.search_hits = hits;
            }
            IpcResponse::Project(proj) => {
                let msg = match self.locale {
                    Locale::Zh => format!("项目「{}」已就绪", proj.name),
                    Locale::En => format!("Project '{}' ready", proj.name),
                };
                self.push_toast(ToastLevel::Success, msg);
                self.selected_project_id = Some(proj.id.clone());
                self.selected_bot_id = None;
                self.drafts.bb_namespace = format!("project:{}", proj.id);
                if let Some(target_tab) = self.navigate_after_project_create.take() {
                    self.active_tab = target_tab;
                    if target_tab == NavTab::Kanban {
                        self.focus_next = Some(FocusTarget::TaskTitle);
                    }
                }
                self.refresh_snapshot();
                self.select_chat_channel("main");
                self.list_capabilities();
                self.list_capability_bindings();
            }
            IpcResponse::Bot(bot) => {
                let verb = if matches!(request, IpcRequest::BotRestart { .. }) {
                    "restarted"
                } else {
                    "spawned"
                };
                self.push_toast(
                    ToastLevel::Success,
                    format!("Bot '{}' ({:?}) {verb}", bot.nickname, bot.engine),
                );
                self.selected_bot_id = Some(bot.id.clone());
                self.refresh_snapshot();
                self.enqueue(IpcRequest::PtyAttach {
                    bot_id: bot.id,
                    cols: 100,
                    rows: 30,
                });
            }
            IpcResponse::InboxItem(item) => {
                let had_optimistic = self.inbox_rollbacks.remove(&item.id).is_some();
                if let Some(existing) = self
                    .snapshot
                    .user_inbox
                    .iter_mut()
                    .find(|i| i.id == item.id)
                {
                    *existing = item.clone();
                }
                if matches!(request, IpcRequest::InboxResolve { .. }) {
                    if is_reversible_inbox_item(&item) {
                        self.last_resolved_inbox_id = Some(item.id.clone());
                    } else {
                        self.last_resolved_inbox_id = None;
                    }
                    if !had_optimistic {
                        self.push_toast(
                            ToastLevel::Success,
                            humanized_inbox_resolve_toast(
                                self.locale,
                                item.category,
                                item.status == InboxStatus::Approved,
                            ),
                        );
                    }
                } else if matches!(request, IpcRequest::InboxReopen { .. }) {
                    if self.last_resolved_inbox_id.as_deref() == Some(item.id.as_str()) {
                        self.last_resolved_inbox_id = None;
                    }
                    if !had_optimistic {
                        self.push_toast(
                            ToastLevel::Info,
                            if self.locale == Locale::Zh {
                                "已撤销操作"
                            } else {
                                "Action undone"
                            },
                        );
                    }
                }
                self.refresh_snapshot();
            }
            IpcResponse::Task(task) => {
                if matches!(request, IpcRequest::TaskUpsert(_)) {
                    self.drafts.task_title.clear();
                    self.drafts.task_description.clear();
                    self.drafts.task_spec_key.clear();
                }
                self.push_toast(
                    ToastLevel::Success,
                    format!(
                        "{} ({})",
                        task.title,
                        swarmoo_core::i18n::task_status_label(self.locale, task.status)
                    ),
                );
                self.selected_task_id = Some(task.id.clone());
                if let Some(existing) = self.snapshot.tasks.iter_mut().find(|t| t.id == task.id) {
                    *existing = task;
                } else {
                    self.snapshot.tasks.push(task);
                }
                self.refresh_snapshot();
            }
            IpcResponse::Config(_) => {
                let msg = match self.locale {
                    Locale::Zh => "设置已保存",
                    Locale::En => "Settings saved",
                };
                self.push_toast(ToastLevel::Success, msg);
                self.refresh_snapshot();
            }
            IpcResponse::RemoteStatus(st) => {
                self.push_toast(
                    ToastLevel::Info,
                    if st.enabled {
                        format!(
                            "Remote access enabled ({})",
                            st.lan_url.as_deref().unwrap_or("listening")
                        )
                    } else {
                        "Remote access disabled".into()
                    },
                );
                self.refresh_snapshot();
            }
            IpcResponse::Quota(q) => {
                self.push_toast(
                    ToastLevel::Info,
                    format!("Quota probed ({} window(s))", q.windows.len()),
                );
                self.refresh_snapshot();
            }
            IpcResponse::Sleepytoken(res) => {
                self.push_toast(
                    if res.ran {
                        ToastLevel::Success
                    } else {
                        ToastLevel::Info
                    },
                    if res.ran {
                        format!(
                            "Sleepytoken dispatched: {}",
                            res.candidate_text.as_deref().unwrap_or("task")
                        )
                    } else {
                        format!(
                            "Sleepytoken skipped: {}",
                            res.reason.as_deref().unwrap_or("no eligible quota")
                        )
                    },
                );
                self.refresh_snapshot();
            }
            IpcResponse::OrchestrationRun(detail) => {
                let run_id = detail.summary.id.clone();
                self.upsert_orchestration_summary(detail.summary.clone());
                if let Some(handoff) = detail.latest_handoff.clone() {
                    self.cache_handoff(handoff);
                }
                if !detail.worker_runs.is_empty() {
                    self.orchestration_worker_runs
                        .insert(run_id.clone(), detail.worker_runs.clone());
                }
                if self.selected_orchestration_id.is_none()
                    || self.selected_orchestration_id.as_deref() == Some(run_id.as_str())
                {
                    self.selected_orchestration_id = Some(run_id);
                    self.selected_orchestration = Some(detail);
                }
            }
            IpcResponse::OrchestrationRuns(runs) => {
                let is_unfiltered = matches!(
                    &request,
                    IpcRequest::OrchestrationList {
                        project_id: None,
                        strategy: None,
                        status: None,
                        limit: None,
                    }
                );
                if is_unfiltered {
                    self.snapshot.orchestrations = runs;
                } else {
                    for run in runs {
                        self.upsert_orchestration_summary(run);
                    }
                }
            }
            IpcResponse::GenerationHandoff(Some(handoff)) => {
                self.selected_handoff_id = Some(handoff.id.clone());
                self.cache_handoff(handoff);
            }
            IpcResponse::GenerationHandoff(None) => {}
            IpcResponse::AuditVerdict(verdict) => {
                if let Some(detail) = self.selected_orchestration.as_mut()
                    && detail.summary.id == verdict.run_id
                {
                    if let Some(existing) = detail
                        .audit_verdicts
                        .iter_mut()
                        .find(|v| v.id == verdict.id)
                    {
                        *existing = verdict;
                    } else {
                        detail.audit_verdicts.push(verdict);
                    }
                }
            }
            IpcResponse::ProposedRatchet(prat) => {
                if let Some(detail) = self.selected_orchestration.as_mut()
                    && detail.summary.id == prat.run_id
                {
                    if let Some(existing) = detail
                        .proposed_ratchets
                        .iter_mut()
                        .find(|p| p.id == prat.id)
                    {
                        *existing = prat;
                    } else {
                        detail.proposed_ratchets.push(prat);
                    }
                }
            }
            IpcResponse::SwarmBusMessage(msg) => {
                self.push_bus_message(msg);
            }
            IpcResponse::SwarmBusMessages(msgs) => {
                if let IpcRequest::SwarmBusRead { ref run_id, .. } = request {
                    for msg in msgs {
                        self.push_bus_message(msg);
                    }
                    self.orchestration_bus.entry(run_id.clone()).or_default();
                } else {
                    for msg in msgs {
                        self.push_bus_message(msg);
                    }
                }
            }
            IpcResponse::Ack { message } => {
                if matches!(
                    request,
                    IpcRequest::BotTeardown { .. }
                        | IpcRequest::BotDelete { .. }
                        | IpcRequest::ProjectDelete { .. }
                        | IpcRequest::CapabilityDeleteOverride { .. }
                        | IpcRequest::CapabilityBindingDelete { .. }
                        | IpcRequest::SkillSetScriptTrust { .. }
                        | IpcRequest::WorkerRunCancel { .. }
                        | IpcRequest::TaskDelete { .. }
                ) {
                    if let IpcRequest::TaskDelete { ref task_id } = request
                        && self.selected_task_id.as_deref() == Some(task_id.as_str())
                    {
                        self.selected_task_id = None;
                    }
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
                    if let IpcRequest::CapabilityBindingDelete { ref binding_id } = request {
                        self.binding_rollbacks.remove(binding_id);
                    }
                    match request {
                        IpcRequest::CapabilityDeleteOverride { .. }
                        | IpcRequest::SkillSetScriptTrust { .. } => self.list_capabilities(),
                        IpcRequest::CapabilityBindingDelete { .. } => {
                            self.list_capability_bindings()
                        }
                        _ => self.refresh_snapshot(),
                    }
                }
                if matches!(request, IpcRequest::TaskDelete { .. }) {
                    self.push_toast(
                        ToastLevel::Success,
                        if self.locale == Locale::Zh {
                            "任务已删除"
                        } else {
                            "Task deleted"
                        },
                    );
                } else if !matches!(
                    request,
                    IpcRequest::PtyAttach { .. }
                        | IpcRequest::PtyInput { .. }
                        | IpcRequest::PtyResize { .. }
                        | IpcRequest::WorkerTerminalAttach { .. }
                        | IpcRequest::CapabilityBindingDelete { .. }
                        | IpcRequest::Ping
                        | IpcRequest::SubscribeEvents
                ) {
                    self.push_toast(ToastLevel::Info, message);
                }
            }
            IpcResponse::PathResult { path } => {
                self.push_toast(ToastLevel::Success, format!("ok: {}", path.display()));
            }
            IpcResponse::InboxItems(_) | IpcResponse::Bots(_) => {}
            IpcResponse::Projects(projects) => {
                if matches!(request, IpcRequest::ProjectBatchUpsert(_)) {
                    let count = projects.len();
                    if self.selected_project_id.is_none()
                        && let Some(first) = projects.first()
                    {
                        self.selected_project_id = Some(first.id.clone());
                        self.drafts.bb_namespace = format!("project:{}", first.id);
                    }
                    let msg = match self.locale {
                        Locale::Zh => format!("已导入 {count} 个项目"),
                        Locale::En => format!("Imported {count} project(s)"),
                    };
                    self.push_toast(ToastLevel::Success, msg);
                    self.refresh_snapshot();
                    self.list_capabilities();
                    self.list_capability_bindings();
                }
            }
            IpcResponse::CasConflict {
                current_version,
                current_value_json,
            } => {
                self.push_toast(
                    ToastLevel::Error,
                    format!("CAS conflict (version={current_version}): {current_value_json}"),
                );
            }
            IpcResponse::ShimVerdict { allow, reason, .. } => {
                self.push_toast(
                    if allow {
                        ToastLevel::Info
                    } else {
                        ToastLevel::Warning
                    },
                    format!("shim allow={allow}: {reason:?}"),
                );
            }
            IpcResponse::Error { code, message } => {
                match &request {
                    IpcRequest::InboxResolve { item_id, .. }
                    | IpcRequest::InboxReopen { item_id } => {
                        if let Some((prev_status, prev_last)) =
                            self.inbox_rollbacks.remove(item_id)
                        {
                            if let Some(it) = self
                                .snapshot
                                .user_inbox
                                .iter_mut()
                                .find(|i| i.id == *item_id)
                            {
                                it.status = prev_status;
                            }
                            self.last_resolved_inbox_id = prev_last;
                        }
                    }
                    IpcRequest::ChatPost { .. } => {
                        if let Some(opt_id) = self.chat_rollbacks.pop_front() {
                            self.chat_messages.retain(|m| m.id != opt_id);
                        }
                    }
                    IpcRequest::CapabilityBindingUpsert(b) => {
                        if let Some(prev) = self.binding_rollbacks.remove(&b.id) {
                            match prev {
                                Some(old) => {
                                    if let Some(slot) = self
                                        .capability_bindings
                                        .iter_mut()
                                        .find(|x| x.id == old.id)
                                    {
                                        *slot = old;
                                    } else {
                                        self.capability_bindings.push(old);
                                    }
                                }
                                None => {
                                    self.capability_bindings.retain(|x| x.id != b.id);
                                }
                            }
                        }
                    }
                    IpcRequest::CapabilityBindingDelete { binding_id } => {
                        if let Some(Some(old)) = self.binding_rollbacks.remove(binding_id) {
                            self.capability_bindings.push(old);
                        }
                    }
                    _ => {}
                }
                self.push_toast(ToastLevel::Error, format!("{code}: {message}"));
            }
        }
    }

    pub fn apply_snapshot(&mut self, mut snapshot: WorkspaceSnapshot) {
        snapshot
            .projects
            .sort_by_key(|p| natural_sort_key(&p.name));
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
            self.list_capabilities();
            self.list_capability_bindings();
        } else if self.capabilities.is_empty() {
            self.list_capabilities();
            self.list_capability_bindings();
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
        self.list_capabilities();
        self.list_capability_bindings();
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
                if self.settings_subtab == SettingsSubTab::Capabilities
                    && self.capabilities.is_empty()
                {
                    self.list_capabilities();
                    self.list_capability_bindings();
                }
            }
            NavTab::Kanban => {
                let ns = self.drafts.bb_namespace.clone();
                if !ns.is_empty() {
                    self.list_bb(ns);
                }
                let pid = self.active_project().map(|p| p.id.as_str());
                let has_tasks = self
                    .snapshot
                    .tasks
                    .iter()
                    .any(|t| pid.is_none_or(|p| t.project_id == p));
                if !has_tasks && self.drafts.bb_subtab == 0 {
                    self.focus_next = Some(FocusTarget::TaskTitle);
                }
            }
            _ => {}
        }
    }

    pub fn on_settings_subtab(&mut self, sub: SettingsSubTab) {
        self.settings_subtab = sub;
        if sub == SettingsSubTab::Capabilities {
            self.list_capabilities();
            self.list_capability_bindings();
        }
    }

    pub fn open_capabilities(&mut self) {
        self.active_tab = NavTab::Settings;
        self.settings_subtab = SettingsSubTab::Capabilities;
        self.list_capabilities();
        self.list_capability_bindings();
    }

    pub fn open_task_board(&mut self) {
        self.active_tab = NavTab::Kanban;
        self.drafts.bb_subtab = 0;
    }

    pub fn open_blackboard(&mut self) {
        self.active_tab = NavTab::Kanban;
        self.drafts.bb_subtab = 1;
    }

    pub fn open_runs(&mut self) {
        self.active_tab = NavTab::Kanban;
        self.drafts.bb_subtab = 2;
        let pid = self.active_project().map(|p| p.id.clone());
        self.list_orchestrations(pid, None, None, None);
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    pub fn start_new_capability_draft(&mut self) {
        self.selected_capability = None;
        self.capability_versions.clear();
        self.selected_skill_file = None;
        self.drafts.cap_skill_file_tab = 0;
        self.drafts.cap_selected_layer = if self.active_project().is_some() {
            AssetLayer::Project
        } else {
            AssetLayer::Global
        };
        match self.capabilities_subtab {
            CapabilitiesSubTab::Skills => {
                self.drafts.cap_selected_id = "my-custom-skill".into();
                self.drafts.cap_editor_content = "---\nname: my-custom-skill\ndescription: Concise summary of when and how to apply this skill\ndefault_mode: on_demand\n---\n\n# My Custom Skill\n\n## Instructions\n- Step 1\n- Step 2\n".into();
            }
            CapabilitiesSubTab::Prompts => {
                self.drafts.cap_selected_id = "worker".into();
                self.drafts.cap_editor_content = "---\nrole: worker\ndisplay_name: Custom Worker\nmodel_slot: coder\nread_only: false\n---\n\n# Worker Instructions\n\nDescribe the behavior and verification bar here.\n".into();
            }
            CapabilitiesSubTab::Scenarios => {
                self.drafts.cap_selected_id = "custom-workflow".into();
                self.drafts.cap_editor_content = "display_name: Custom Workflow\ndescription: Standard feature workflow with checks\ndefault_lane: standard\nprompt_override: null\nprompt_version:\n  kind: latest\nskills: []\nratchets: []\n".into();
            }
        }
        self.cap_editor_dirty = true;
    }

    pub fn push_toast(&mut self, level: ToastLevel, text: impl Into<String>) {
        let text = text.into();
        self.status_banner = Some(text.clone());
        self.toast = Some(ToastMessage {
            level,
            text,
            created_at_secs: self.now_secs,
        });
    }

    pub fn set_locale(&mut self, next: Locale) {
        if self.locale == next {
            return;
        }
        self.locale = next;
        self.update_config(ConfigPatch {
            locale: Some(next),
            ..ConfigPatch::default()
        });
    }

    pub fn on_capabilities_subtab(&mut self, sub: CapabilitiesSubTab) {
        self.capabilities_subtab = sub;
        self.selected_capability = None;
        self.capability_versions.clear();
        self.selected_skill_file = None;
        self.drafts.cap_selected_id.clear();
        self.drafts.cap_editor_content.clear();
        self.drafts.cap_skill_file_tab = 0;
        self.cap_editor_dirty = false;
        self.list_capabilities();
    }

    pub fn filtered_capabilities(&self) -> Vec<&CapabilitySummary> {
        let target_kind = self.capabilities_subtab.kind();
        let tokens: Vec<String> = self
            .drafts
            .cap_query
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .collect();
        self.capabilities
            .iter()
            .filter(|c| c.kind == target_kind)
            .filter(|c| {
                self.drafts
                    .cap_layer_filter
                    .is_none_or(|layer| c.layer == layer)
            })
            .filter(|c| {
                if tokens.is_empty() {
                    return true;
                }
                let hay = format!("{} {} {}", c.id, c.display_name, c.description)
                    .to_ascii_lowercase();
                tokens.iter().all(|t| hay.contains(t))
            })
            .collect()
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
        let lane_filter = self.kanban_lane_filter;
        let mut cols = KanbanColumns::default();
        for task in self
            .snapshot
            .tasks
            .iter()
            .filter(|t| t.orchestration_run_id.is_none())
            .filter(|t| pid.is_none_or(|p| t.project_id == p))
            .filter(|t| lane_filter.is_none_or(|l| t.lane == l))
        {
            match task.status {
                TaskStatus::Pending => cols.pending.push(task),
                TaskStatus::InProgress => cols.in_progress.push(task),
                TaskStatus::Ratcheting => cols.ratcheting.push(task),
                TaskStatus::ReadyForReview => cols.ready_for_review.push(task),
                TaskStatus::Reviewing => cols.reviewing.push(task),
                TaskStatus::Rework => cols.rework.push(task),
                TaskStatus::RaceJudging => cols.race_judging.push(task),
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
                label: swarmoo_core::i18n::inbox_category_label(self.locale, item.category)
                    .to_string(),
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

    pub fn batch_upsert_projects(&mut self, specs: Vec<ProjectSpec>) {
        if specs.is_empty() {
            return;
        }
        self.enqueue(IpcRequest::ProjectBatchUpsert(specs));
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
                spawn_admin: false,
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

    pub fn quick_spawn_bot(
        &mut self,
        project_id: impl Into<String>,
        engine: EngineKind,
        role: BotRole,
        slot: ModelSlot,
    ) {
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

    pub fn submit_review(
        &mut self,
        task_id: impl Into<String>,
        winner_candidate: Option<String>,
        summary: impl Into<String>,
        findings: Vec<ReviewFinding>,
    ) {
        self.enqueue(IpcRequest::TaskReviewSubmit {
            task_id: task_id.into(),
            reviewer_id: Some("human".into()),
            winner_candidate,
            summary: summary.into(),
            findings,
        });
    }

    pub fn adjudicate_finding(
        &mut self,
        task_id: impl Into<String>,
        round: u32,
        finding_index: usize,
        adjudication: FindingAdjudication,
        note: Option<String>,
    ) {
        self.enqueue(IpcRequest::TaskAdjudicateFinding {
            task_id: task_id.into(),
            round,
            finding_index,
            adjudication,
            note,
        });
    }

    pub fn run_task_ratchets(&mut self, task_id: impl Into<String>) {
        self.enqueue(IpcRequest::TaskRunRatchets {
            task_id: task_id.into(),
        });
    }

    fn upsert_orchestration_summary(&mut self, summary: OrchestrationRunSummary) {
        if let Some(existing) = self
            .snapshot
            .orchestrations
            .iter_mut()
            .find(|s| s.id == summary.id)
        {
            *existing = summary;
        } else {
            self.snapshot.orchestrations.push(summary);
        }
    }

    fn cache_handoff(&mut self, handoff: GenerationHandoff) {
        let entries = self
            .orchestration_handoffs
            .entry(handoff.run_id.clone())
            .or_default();
        if let Some(existing) = entries.iter_mut().find(|h| h.id == handoff.id) {
            *existing = handoff;
        } else {
            entries.push(handoff);
            entries.sort_by_key(|h| (h.generation_to, h.created_at));
        }
    }

    fn push_bus_message(&mut self, msg: SwarmBusMessage) {
        let entries = self
            .orchestration_bus
            .entry(msg.run_id.clone())
            .or_default();
        if let Some(existing) = entries.iter_mut().find(|m| m.seq == msg.seq) {
            *existing = msg;
        } else {
            entries.push(msg);
            entries.sort_by_key(|m| m.seq);
        }
    }

    pub fn list_orchestrations(
        &mut self,
        project_id: Option<String>,
        strategy: Option<OrchestrationStrategyInput>,
        status: Option<OrchestrationRunStatus>,
        limit: Option<usize>,
    ) {
        self.enqueue(IpcRequest::OrchestrationList {
            project_id,
            strategy,
            status,
            limit,
        });
    }

    pub fn select_orchestration(&mut self, run_id: impl Into<String>) {
        let run_id = run_id.into();
        self.selected_orchestration_id = Some(run_id.clone());
        self.enqueue(IpcRequest::OrchestrationGet {
            run_id: run_id.clone(),
        });
        self.read_swarm_bus(run_id.clone(), None, None, Some(200), None);
        self.list_orchestration_worker_runs(run_id);
    }

    pub fn start_orchestration(&mut self, spec: OrchestrationStartSpec) {
        self.enqueue(IpcRequest::OrchestrationStart(spec));
    }

    pub fn pause_orchestration(&mut self, run_id: impl Into<String>, reason: Option<String>) {
        self.enqueue(IpcRequest::OrchestrationPause {
            run_id: run_id.into(),
            reason,
        });
    }

    pub fn resume_orchestration(
        &mut self,
        run_id: impl Into<String>,
        steering_note: Option<String>,
        add_constraints: Vec<String>,
        budget_top_up: Option<BudgetTopUp>,
        retry_milestone_id: Option<String>,
    ) {
        self.enqueue(IpcRequest::OrchestrationResume {
            run_id: run_id.into(),
            steering_note,
            add_constraints,
            budget_top_up,
            retry_milestone_id,
        });
    }

    pub fn cancel_orchestration(&mut self, run_id: impl Into<String>) {
        self.enqueue(IpcRequest::OrchestrationCancel {
            run_id: run_id.into(),
        });
    }

    pub fn rotate_orchestration(&mut self, run_id: impl Into<String>, reason: Option<String>) {
        self.enqueue(IpcRequest::OrchestrationRotate {
            run_id: run_id.into(),
            reason,
        });
    }

    pub fn approve_orchestration_plan(
        &mut self,
        run_id: impl Into<String>,
        approved: bool,
        note: Option<String>,
    ) {
        self.enqueue(IpcRequest::OrchestrationApprovePlan {
            run_id: run_id.into(),
            approved,
            note,
        });
    }

    pub fn approve_proposed_ratchet(
        &mut self,
        run_id: impl Into<String>,
        proposed_ratchet_id: impl Into<String>,
        approved: bool,
        note: Option<String>,
    ) {
        self.enqueue(IpcRequest::OrchestrationApproveRatchet {
            run_id: run_id.into(),
            proposed_ratchet_id: proposed_ratchet_id.into(),
            approved,
            note,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn adjudicate_orchestration_finding(
        &mut self,
        run_id: impl Into<String>,
        milestone_scope: impl Into<String>,
        audit_attempt: u32,
        layer: AuditLayer,
        finding_index: usize,
        adjudication: FindingAdjudication,
        note: Option<String>,
    ) {
        self.enqueue(IpcRequest::OrchestrationAdjudicateFinding {
            run_id: run_id.into(),
            milestone_scope: milestone_scope.into(),
            audit_attempt,
            layer,
            finding_index,
            adjudication,
            note,
        });
    }

    pub fn get_orchestration_handoff(
        &mut self,
        run_id: impl Into<String>,
        generation: Option<u32>,
        handoff_id: Option<String>,
    ) {
        self.enqueue(IpcRequest::OrchestrationHandoffGet {
            run_id: run_id.into(),
            generation,
            handoff_id,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn post_swarm_bus(
        &mut self,
        run_id: impl Into<String>,
        channel: Option<String>,
        kind: SwarmBusKind,
        content: impl Into<String>,
        mentions: Vec<String>,
        reply_to_seq: Option<u64>,
        requires_ack: Option<bool>,
    ) {
        self.enqueue(IpcRequest::SwarmBusPost {
            run_id: run_id.into(),
            channel,
            kind,
            content: content.into(),
            mentions,
            reply_to_seq,
            requires_ack,
        });
    }

    pub fn read_swarm_bus(
        &mut self,
        run_id: impl Into<String>,
        channel: Option<String>,
        since_seq: Option<u64>,
        limit: Option<usize>,
        mention_target: Option<String>,
    ) {
        self.enqueue(IpcRequest::SwarmBusRead {
            run_id: run_id.into(),
            channel,
            since_seq,
            limit,
            mention_target,
        });
    }

    pub fn ack_swarm_bus(&mut self, run_id: impl Into<String>, seq: u64) {
        self.enqueue(IpcRequest::SwarmBusAck {
            run_id: run_id.into(),
            seq,
        });
    }

    pub fn list_orchestration_worker_runs(&mut self, run_id: impl Into<String>) {
        self.enqueue(IpcRequest::WorkerRunList {
            project_id: None,
            task_id: None,
            orchestration_run_id: Some(run_id.into()),
            status: None,
            limit: Some(200),
        });
    }

    pub fn attach_worker_terminal(&mut self, run_id: impl Into<String>, cols: u16, rows: u16) {
        let id = run_id.into();
        self.attached_run_id = Some(id.clone());
        self.enqueue(IpcRequest::WorkerTerminalAttach {
            run_id: id,
            cols,
            rows,
        });
    }

    pub fn cancel_worker_run(&mut self, run_id: impl Into<String>) {
        self.enqueue(IpcRequest::WorkerRunCancel {
            run_id: run_id.into(),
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
        let project_id = project_id.into();
        let content = content.into();
        self.optimistic_seq = self.optimistic_seq.wrapping_add(1);
        let opt_id = format!("optimistic-{}", self.optimistic_seq);
        self.chat_rollbacks.push_back(opt_id.clone());
        self.chat_messages.push(ChatMessage {
            id: opt_id,
            project_id: project_id.clone(),
            channel_id: self.selected_channel_id.clone(),
            sender_bot_id: "human".into(),
            priority: PRIORITY_HUMAN,
            content: content.clone(),
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        });
        self.enqueue(IpcRequest::ChatPost {
            project_id,
            channel_id: self.selected_channel_id.clone(),
            sender_id: "human".into(),
            content,
        });
    }

    pub fn resolve_inbox(
        &mut self,
        item_id: impl Into<String>,
        approved: bool,
        note: Option<String>,
    ) {
        let item_id = item_id.into();
        if let Some(it) = self
            .snapshot
            .user_inbox
            .iter_mut()
            .find(|i| i.id == item_id)
        {
            let prev_status = it.status;
            let prev_last = self.last_resolved_inbox_id.clone();
            let category = it.category;
            let reversible = is_reversible_inbox_item(it);
            it.status = if approved {
                InboxStatus::Approved
            } else {
                InboxStatus::Rejected
            };
            self.inbox_rollbacks
                .insert(item_id.clone(), (prev_status, prev_last));
            self.last_resolved_inbox_id = reversible.then(|| item_id.clone());
            self.push_toast(
                ToastLevel::Success,
                humanized_inbox_resolve_toast(self.locale, category, approved),
            );
        }
        self.enqueue(IpcRequest::InboxResolve {
            item_id,
            approved,
            note,
        });
    }

    pub fn reopen_inbox(&mut self, item_id: impl Into<String>) {
        let item_id = item_id.into();
        if let Some(it) = self
            .snapshot
            .user_inbox
            .iter_mut()
            .find(|i| i.id == item_id)
        {
            let prev_status = it.status;
            let prev_last = self.last_resolved_inbox_id.clone();
            it.status = InboxStatus::Pending;
            self.inbox_rollbacks
                .insert(item_id.clone(), (prev_status, prev_last));
            if self.last_resolved_inbox_id.as_deref() == Some(item_id.as_str()) {
                self.last_resolved_inbox_id = None;
            }
            self.push_toast(
                ToastLevel::Info,
                if self.locale == Locale::Zh {
                    "已撤销操作"
                } else {
                    "Action undone"
                },
            );
        }
        self.enqueue(IpcRequest::InboxReopen { item_id });
    }

    pub fn upsert_task(&mut self, spec: TaskSpec) {
        self.enqueue(IpcRequest::TaskUpsert(spec));
    }

    pub fn cancel_task(&mut self, task_id: impl Into<String>) {
        self.enqueue(IpcRequest::TaskCancel {
            task_id: task_id.into(),
        });
    }

    pub fn delete_task(&mut self, task_id: impl Into<String>) {
        self.enqueue(IpcRequest::TaskDelete {
            task_id: task_id.into(),
        });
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

    pub fn list_capabilities(&mut self) {
        self.enqueue(IpcRequest::CapabilityList {
            kind: None,
            project_id: self.selected_project_id.clone(),
            query: None,
        });
    }

    pub fn get_capability(&mut self, kind: CapabilityKind, id: impl Into<String>, version: VersionPin) {
        self.enqueue(IpcRequest::CapabilityGet {
            kind,
            id: id.into(),
            project_id: self.selected_project_id.clone(),
            version,
        });
    }

    pub fn save_capability(
        &mut self,
        kind: CapabilityKind,
        id: impl Into<String>,
        layer: AssetLayer,
        content: impl Into<String>,
        note: Option<String>,
    ) {
        let layer = match layer {
            AssetLayer::Builtin => AssetLayer::Global,
            other => other,
        };
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::CapabilitySave {
            kind,
            id: id.into(),
            layer,
            project_id,
            content: content.into(),
            note,
        });
    }

    pub fn delete_capability_override(
        &mut self,
        kind: CapabilityKind,
        id: impl Into<String>,
        layer: AssetLayer,
    ) {
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::CapabilityDeleteOverride {
            kind,
            id: id.into(),
            layer,
            project_id,
        });
    }

    pub fn list_capability_versions(
        &mut self,
        kind: CapabilityKind,
        id: impl Into<String>,
        layer: AssetLayer,
    ) {
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::CapabilityVersions {
            kind,
            id: id.into(),
            layer,
            project_id,
        });
    }

    pub fn rollback_capability(
        &mut self,
        kind: CapabilityKind,
        id: impl Into<String>,
        layer: AssetLayer,
        target_version: u32,
    ) {
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::CapabilityRollback {
            kind,
            id: id.into(),
            layer,
            project_id,
            target_version,
        });
    }

    pub fn import_skill_dir(&mut self, src_dir: PathBuf, layer: AssetLayer) {
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::SkillImportDir {
            src_dir,
            layer,
            project_id,
        });
    }

    pub fn set_skill_script_trust(
        &mut self,
        skill_id: impl Into<String>,
        layer: AssetLayer,
        trusted: bool,
    ) {
        let project_id = (layer == AssetLayer::Project)
            .then(|| self.selected_project_id.clone())
            .flatten();
        self.enqueue(IpcRequest::SkillSetScriptTrust {
            skill_id: skill_id.into(),
            layer,
            project_id,
            trusted,
        });
    }

    pub fn read_skill_file(&mut self, skill_id: impl Into<String>, subpath: Option<String>) {
        self.enqueue(IpcRequest::SkillRead {
            skill_id: skill_id.into(),
            subpath,
            project_id: self.selected_project_id.clone(),
            caller_id: Some("human".into()),
            bundle_hash: None,
        });
    }

    pub fn list_capability_bindings(&mut self) {
        self.enqueue(IpcRequest::CapabilityBindingList {
            project_id: self.selected_project_id.clone(),
        });
    }

    pub fn upsert_capability_binding(&mut self, binding: CapabilityBinding) {
        let prev = self
            .capability_bindings
            .iter()
            .find(|b| b.id == binding.id)
            .cloned();
        self.binding_rollbacks.insert(binding.id.clone(), prev);
        if let Some(slot) = self
            .capability_bindings
            .iter_mut()
            .find(|b| b.id == binding.id)
        {
            *slot = binding.clone();
        } else {
            self.capability_bindings.push(binding.clone());
        }
        self.push_toast(
            ToastLevel::Success,
            humanized_binding_toast(self.locale, &binding),
        );
        self.enqueue(IpcRequest::CapabilityBindingUpsert(binding));
    }

    pub fn delete_capability_binding(&mut self, binding_id: impl Into<String>) {
        let binding_id = binding_id.into();
        let prev = self
            .capability_bindings
            .iter()
            .find(|b| b.id == binding_id)
            .cloned();
        self.binding_rollbacks.insert(binding_id.clone(), prev);
        self.capability_bindings.retain(|b| b.id != binding_id);
        self.push_toast(
            ToastLevel::Info,
            if self.locale == Locale::Zh {
                "已解绑"
            } else {
                "Unbound"
            },
        );
        self.enqueue(IpcRequest::CapabilityBindingDelete { binding_id });
    }

    pub fn preview_capabilities(
        &mut self,
        project_id: impl Into<String>,
        role: BotRole,
        bot_id: Option<String>,
        task_spec: Option<TaskSpec>,
    ) {
        self.enqueue(IpcRequest::CapabilityPreview {
            project_id: project_id.into(),
            role,
            bot_id,
            task_spec: task_spec.map(Box::new),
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

pub fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn parse_version_pin(raw: &str) -> VersionPin {
    let trimmed = raw.trim().trim_start_matches(['@', 'v', 'V']);
    match trimmed.parse::<u32>() {
        Ok(v) if v >= 1 => VersionPin::Pinned(v),
        _ => VersionPin::Latest,
    }
}
