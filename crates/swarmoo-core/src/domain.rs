use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::Config;

pub const PRIORITY_HUMAN: i32 = 100;
pub const PRIORITY_ADMIN: i32 = 50;
pub const PRIORITY_WORKER: i32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRole {
    Human,
    Admin,
    Planner,
    Worker,
    Reviewer,
}

impl BotRole {
    pub const fn default_model_slot(self) -> ModelSlot {
        match self {
            Self::Admin | Self::Planner => ModelSlot::Planner,
            Self::Worker | Self::Human => ModelSlot::Coder,
            Self::Reviewer => ModelSlot::Reviewer,
        }
    }

    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Planner | Self::Reviewer)
    }

    pub const fn default_bare_profile(self) -> bool {
        matches!(self, Self::Worker | Self::Reviewer)
    }

    pub const fn uses_worktree(self) -> bool {
        matches!(self, Self::Worker)
    }

    pub const fn priority(self) -> i32 {
        match self {
            Self::Human => PRIORITY_HUMAN,
            Self::Admin => PRIORITY_ADMIN,
            Self::Planner | Self::Worker | Self::Reviewer => PRIORITY_WORKER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotState {
    Idle,
    Thinking,
    Coding,
    Running,
    Communicating,
    Reviewing,
    WaitingHuman,
    Done,
    Error,
    Sleeping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyMode {
    Tiered,
    Yolo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSlot {
    Planner,
    Coder,
    Reviewer,
    AutomationSummarizer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    ClaudeCode,
    Codex,
    Agy,
    OpenCode,
    Pi,
    DshTui,
}

impl EngineKind {
    pub const fn is_tier1(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Codex | Self::Agy)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JrpgTheme {
    HeroesDemonLord,
    Office,
    Classroom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxScope {
    User,
    Bot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxCategory {
    Decision,
    Approval,
    Blocker,
    Deliverable,
    Request,
    Error,
    Wake,
}

impl InboxCategory {
    pub const fn is_user_facing(self) -> bool {
        matches!(
            self,
            Self::Decision | Self::Approval | Self::Blocker | Self::Deliverable
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxStatus {
    Pending,
    Approved,
    Rejected,
    Resolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    ReadyForReview,
    Rework,
    Done,
    Blocked,
    Escalated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Pending,
    Processing,
    Done,
    Dead,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    Hot,
    Warm,
    Cold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    #[default]
    En,
    Zh,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub primary_repo_path: PathBuf,
    pub readonly_repos: Vec<PathBuf>,
    pub safety_mode: SafetyMode,
    pub jrpg_theme: JrpgTheme,
    pub template_source: Option<String>,
    pub config_json: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bot {
    pub id: String,
    pub project_id: String,
    pub nickname: String,
    pub avatar_id: String,
    pub engine: EngineKind,
    pub role: BotRole,
    pub model_slot: ModelSlot,
    pub safety_mode: Option<SafetyMode>,
    pub account_profile: Option<String>,
    pub mcp_enabled: bool,
    pub state: BotState,
    pub worktree_path: Option<PathBuf>,
    pub bare_profile: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub project_id: String,
    pub channel_id: String,
    pub sender_bot_id: String,
    pub priority: i32,
    pub content: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub scope: InboxScope,
    pub target_bot_id: Option<String>,
    pub project_id: Option<String>,
    pub category: InboxCategory,
    pub status: InboxStatus,
    pub payload_json: String,
    pub pow_evidence_json: Option<String>,
    pub priority: i32,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackboardEntry {
    pub namespace: String,
    pub key: String,
    pub version: u64,
    pub value_json: String,
    pub updated_by: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackboardTask {
    pub id: String,
    pub project_id: String,
    pub swarm_id: Option<String>,
    pub title: String,
    pub deps: Vec<String>,
    pub assignee_bot_id: Option<String>,
    pub reviewer_bot_id: Option<String>,
    pub branch: Option<String>,
    pub status: TaskStatus,
    pub pow_status: Option<String>,
    pub pow_evidence_json: Option<String>,
    pub review_rounds: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledEvent {
    pub id: String,
    pub dedup_key: String,
    pub kind: String,
    pub target_bot_id: Option<String>,
    pub priority: i32,
    pub payload_json: String,
    pub attempts: u32,
    pub next_retry_at: i64,
    pub status: EventStatus,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectSpec {
    pub id: Option<String>,
    pub name: String,
    pub primary_repo_path: PathBuf,
    pub readonly_repos: Vec<PathBuf>,
    pub safety_mode: SafetyMode,
    pub jrpg_theme: JrpgTheme,
    pub template_source: Option<String>,
    pub config_json: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotSpawnSpec {
    pub id: Option<String>,
    pub project_id: String,
    pub nickname: Option<String>,
    pub avatar_id: Option<String>,
    pub engine: EngineKind,
    pub role: BotRole,
    pub model_slot: ModelSlot,
    pub safety_mode: Option<SafetyMode>,
    pub account_profile: Option<String>,
    pub mcp_enabled: bool,
    pub bare_profile: bool,
    pub worktree_slug: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxNew {
    pub scope: InboxScope,
    pub target_bot_id: Option<String>,
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_bot_id: Option<String>,
    pub category: InboxCategory,
    pub payload_json: String,
    pub pow_evidence_json: Option<String>,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: Option<String>,
    pub project_id: String,
    pub swarm_id: Option<String>,
    pub title: String,
    pub deps: Vec<String>,
    pub assignee_bot_id: Option<String>,
    pub reviewer_bot_id: Option<String>,
    pub branch: Option<String>,
    pub status: Option<TaskStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowCommandResult {
    pub command: String,
    pub exit_code: i32,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowEvidence {
    pub commands: Vec<PowCommandResult>,
    pub diff_stat: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptRecord {
    pub role: String,
    pub content: String,
    pub is_override: bool,
    pub frontmatter: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub engine: EngineKind,
    pub account_profile: Option<String>,
    pub window: String,
    pub remaining_pct: f32,
    pub resets_at_epoch_secs: Option<i64>,
    pub rate_limited: bool,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub captured_at: i64,
    pub windows: Vec<QuotaWindow>,
    pub blocked_engines: Vec<EngineKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerBucket {
    pub key: String,
    pub turns: u64,
    pub duration_ms: u64,
    pub breaker_trips: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct LedgerSummary {
    pub total_turns: u64,
    pub total_duration_ms: u64,
    pub breaker_trips: u64,
    pub by_project: Vec<LedgerBucket>,
    pub by_bot: Vec<LedgerBucket>,
    pub by_slot: Vec<LedgerBucket>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RemoteStatus {
    pub enabled: bool,
    pub lan_url: Option<String>,
    pub tunnel_url: Option<String>,
    pub bookmark_signature_hex: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: String,
    pub tier: MemoryTier,
    pub ref_key: String,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub projects: Vec<Project>,
    pub bots: Vec<Bot>,
    pub tasks: Vec<BlackboardTask>,
    pub user_inbox: Vec<InboxItem>,
    pub quota: QuotaSnapshot,
    pub ledger: LedgerSummary,
    pub remote: RemoteStatus,
    pub config: Config,
}
