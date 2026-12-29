use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::orchestration::{CompletionCriterion, OrchestrationRunSummary};

pub const PRIORITY_HUMAN: i32 = 100;
pub const PRIORITY_ADMIN: i32 = 50;
pub const PRIORITY_WORKER: i32 = 10;

/// Resident Bot or Worker role. `BotRole::Human` is removed in clean break;
/// human actions use `sender_id = "human"` with `PRIORITY_HUMAN = 100`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRole {
    Admin,
    Planner,
    Worker,
    Reviewer,
}

impl BotRole {
    pub const fn default_model_slot(self) -> ModelSlot {
        match self {
            Self::Admin | Self::Planner => ModelSlot::Planner,
            Self::Worker => ModelSlot::Coder,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLane {
    Fast,     // Lane A: Worker + Daemon Ratchets, 0 independent review
    #[default]
    Standard, // Lane B: Worker + Ratchets + 1 heterogeneous Specialist Reviewer (max 1 rework)
    Full,     // Lane C: Spec required + optional 2-worktree Race + 1 Final Reviewer
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutionMode {
    #[default]
    Single,
    Race, // Valid only with RiskLane::Full on a Git repository
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Blocked,        // Waiting on unmet DAG deps or missing Lane C spec / human confirmation
    #[default]
    Pending,        // All deps Done; eligible for ScopeLease acquisition & Worker dispatch
    InProgress,     // Active Implementer or Race candidate WorkerRun(s) executing
    Ratcheting,     // Daemon executing trusted Ratchets & write_allowlist checks
    ReadyForReview, // Ratchets passed; awaiting heterogeneous Reviewer dispatch
    Reviewing,      // Read-only SpecialistReviewer or FinalReviewer executing
    Rework,         // Accepted BLOCKER(s) queued for session-resumed Worker rework (round < 2)
    RaceJudging,    // Both Race candidates completed Ratchets; FinalReviewer selecting winner
    Done,           // Completed, merged/verified, ScopeLease released, downstream DAG notified
    Escalated,      // Hit 2-round review cap, Ratchet repair cap, or explicit blocker -> User Inbox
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

// --- Unified Capability Library Models ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Prompt,
    Skill,
    Scenario,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetLayer {
    Builtin,
    Global,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillActivationMode {
    Always,
    #[default]
    OnDemand,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "version")]
pub enum VersionPin {
    #[default]
    Latest,
    Pinned(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptFrontmatter {
    pub id: Option<String>,
    pub display_name: Option<String>,
    pub summary: Option<String>,
    pub model_slot: Option<ModelSlot>,
    pub read_only: bool,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub frontmatter: PromptFrontmatter,
    pub raw_markdown: String,
    pub stripped_body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    pub default_mode: SkillActivationMode,
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScriptTrust {
    #[default]
    Untrusted,
    Trusted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub frontmatter: SkillFrontmatter,
    pub raw_markdown: String,
    pub stripped_body: String,
    pub references: Vec<String>,
    pub scripts: Vec<String>,
    pub script_trust: SkillScriptTrust,
    pub hit_count: u64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillTelemetryRecord {
    pub skill_id: String,
    pub hit_count: u64,
    pub last_used_at: Option<i64>,
    pub last_caller_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedSkillReport {
    pub asset: SkillAsset,
    pub scripts_tree_sha256: Option<String>,
    #[serde(default)]
    pub imported_ids: Vec<String>,
    #[serde(default)]
    pub batch: Vec<SkillAsset>,
    #[serde(default)]
    pub batch_script_hashes: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatchetSpec {
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_ratchet_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub working_subdir: Option<String>,
}

pub const fn default_ratchet_timeout_secs() -> u64 {
    300
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBindingEntry {
    pub skill_id: String,
    pub op: BindOp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
pub enum BindOp {
    Add {
        mode: SkillActivationMode,
        #[serde(default)]
        version: VersionPin,
    },
    Disable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub display_name: String,
    pub description: String,
    pub default_lane: RiskLane,
    pub prompt_override: Option<String>,
    pub prompt_version: VersionPin,
    pub skills: Vec<SkillBindingEntry>,
    pub ratchets: Vec<RatchetSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "asset")]
pub enum CapabilityAsset {
    Prompt(PromptAsset),
    Skill(SkillAsset),
    Scenario(ScenarioAsset),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySummary {
    pub kind: CapabilityKind,
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub display_name: String,
    pub description: String,
    pub default_mode: Option<SkillActivationMode>,
    pub default_lane: Option<RiskLane>,
    pub script_trust: Option<SkillScriptTrust>,
    pub has_scripts: bool,
    pub hit_count: u64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityVersionRecord {
    pub kind: CapabilityKind,
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub created_at: i64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "scope_kind", content = "scope_id")]
pub enum BindingScope {
    Global,
    Project(String),
    Role(BotRole),
    Bot(String),
    Task(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityBinding {
    pub id: String,
    /// `""` (empty string) for Global / Global-Role scope so SQLite UNIQUE constraints hold.
    #[serde(default)]
    pub project_id: String,
    pub scope: BindingScope,
    pub prompt_override: Option<String>,
    #[serde(default)]
    pub prompt_version: VersionPin,
    #[serde(default)]
    pub scenarios: Vec<String>,
    #[serde(default)]
    pub skill_ops: Vec<SkillBindingEntry>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSkillEntry {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub mode: SkillActivationMode,
    pub description: String,
    pub stripped_body: String,
    pub root_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcedRunPolicy {
    pub model_slot: ModelSlot,
    pub read_only: bool,
    pub allowed_swarmoo_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCapabilityBundle {
    pub bundle_hash: String,
    pub prompt_id: String,
    pub prompt_version: u32,
    pub prompt_layer: AssetLayer,
    pub prompt_body: String,
    pub always_skills: Vec<ResolvedSkillEntry>,
    pub on_demand_skills: Vec<ResolvedSkillEntry>,
    pub effective_lane: RiskLane,
    pub ratchets: Vec<RatchetSpec>,
    pub policy: EnforcedRunPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityPreviewResult {
    pub bundle: ResolvedCapabilityBundle,
    pub hot_context_md: String,
    pub estimated_tokens: usize,
    pub budget_tokens: usize,
}

// --- Scheduler, Review, Lease & Worker Run Models ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSeverity {
    Blocker,
    Nit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingAdjudication {
    Accept,
    Drop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: ReviewSeverity,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub rationale: String,
    pub adjudication: Option<FindingAdjudication>,
    pub adjudication_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReport {
    pub round: u32,
    pub reviewer_run_id: String,
    pub reviewer_engine: EngineKind,
    pub is_final_audit: bool,
    pub winner_candidate: Option<String>,
    pub approved: bool,
    pub summary: String,
    pub findings: Vec<ReviewFinding>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatchetResult {
    pub ratchet_id: String,
    pub command: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub summary: String,
    pub verified_by_daemon: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRunRole {
    Implementer,
    SpecialistReviewer,
    FinalReviewer,
    RaceCandidateA,
    RaceCandidateB,
    Planner,
    Challenger,
    SpecAuditor,
    AdversarialAuditor,
    HandoffDistiller,
}

impl WorkerRunRole {
    pub const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::SpecialistReviewer
                | Self::FinalReviewer
                | Self::Planner
                | Self::Challenger
                | Self::SpecAuditor
                | Self::AdversarialAuditor
                | Self::HandoffDistiller
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRunStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRunRecord {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub parent_run_id: Option<String>,
    pub attempt: u32,
    pub role: WorkerRunRole,
    pub engine: EngineKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cli_session_id: Option<String>,
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub bundle_hash: String,
    pub read_only: bool,
    pub status: WorkerRunStatus,
    pub exit_code: Option<i32>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub fallback_warning: Option<String>,
    pub error_summary: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    #[serde(default)]
    pub orchestration_run_id: Option<String>,
    #[serde(default)]
    pub milestone_id: Option<String>,
    #[serde(default)]
    pub generation: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLeaseRecord {
    pub lease_id: String,
    pub project_id: String,
    pub task_id: String,
    pub holder_run_id: String,
    pub scope: String,
    pub write_allowlist: Vec<String>,
    pub acquired_at: i64,
}

// --- Core Entities ---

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
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub lane: RiskLane,
    #[serde(default)]
    pub execution_mode: TaskExecutionMode,
    #[serde(default = "default_task_scope")]
    pub scope: String,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub scenarios: Vec<String>,
    #[serde(default)]
    pub prompt_override: Option<String>,
    #[serde(default)]
    pub skill_ops: Vec<SkillBindingEntry>,
    #[serde(default)]
    pub ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    pub spec_key: Option<String>,
    #[serde(default)]
    pub race_engines: Vec<EngineKind>,
    #[serde(default)]
    pub active_run_ids: Vec<String>,
    #[serde(default)]
    pub winner_run_id: Option<String>,
    #[serde(default)]
    pub resolved_bundle_hash: Option<String>,
    #[serde(default)]
    pub assignee_bot_id: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    pub status: TaskStatus,
    #[serde(default)]
    pub pow_status: Option<String>,
    #[serde(default)]
    pub pow_evidence_json: Option<String>,
    #[serde(default)]
    pub review_rounds: u32,
    #[serde(default)]
    pub ratchet_attempts: u32,
    #[serde(default)]
    pub review_reports: Vec<ReviewReport>,
    #[serde(default)]
    pub orchestration_run_id: Option<String>,
    #[serde(default)]
    pub milestone_id: Option<String>,
    #[serde(default)]
    pub local_task_id: Option<String>,
    #[serde(default)]
    pub criteria: Vec<CompletionCriterion>,
}

pub fn default_task_scope() -> String {
    "repo-root".to_string()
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
    #[serde(default)]
    pub spawn_admin: bool,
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
    #[serde(default)]
    pub swarm_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub lane: RiskLane,
    #[serde(default)]
    pub execution_mode: TaskExecutionMode,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub scenarios: Vec<String>,
    #[serde(default)]
    pub prompt_override: Option<String>,
    #[serde(default)]
    pub skill_ops: Vec<SkillBindingEntry>,
    #[serde(default)]
    pub ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    pub spec_key: Option<String>,
    #[serde(default)]
    pub race_engines: Vec<EngineKind>,
    #[serde(default)]
    pub assignee_bot_id: Option<String>,
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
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
    #[serde(default)]
    pub ratchets: Vec<RatchetResult>,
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
    #[serde(default)]
    pub active_runs: Vec<WorkerRunRecord>,
    #[serde(default)]
    pub scope_leases: Vec<ScopeLeaseRecord>,
    #[serde(default)]
    pub orchestrations: Vec<OrchestrationRunSummary>,
    pub quota: QuotaSnapshot,
    pub ledger: LedgerSummary,
    pub remote: RemoteStatus,
    pub config: Config,
}
