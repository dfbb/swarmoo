use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::domain::{
    EngineKind, RatchetSpec, ReviewFinding, RiskLane, WorkerRunRecord, default_task_scope,
};

pub const DEFAULT_EXPLORE_CANDIDATES: u32 = 1;
pub const DEFAULT_MAX_ROUNDS: u32 = 4;
pub const DEFAULT_PLATEAU_LIMIT: u32 = 2;
pub const DEFAULT_SWARM_MAX_PARALLEL_WORKERS: usize = 4;
pub const DEFAULT_MAX_GENERATIONS: u32 = 20;
pub const DEFAULT_MAX_TURNS_PER_GENERATION: u32 = 20;
pub const DEFAULT_GENERATION_TOKEN_RATIO: f32 = 0.70;
pub const DEFAULT_GENERATION_WALL_CLOCK_SECS: u64 = 3600;
pub const DEFAULT_NO_PROGRESS_STREAK_LIMIT: u32 = 3;
pub const DEFAULT_DISTILLER_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_DISTILLER_MAX_TOKENS: usize = 600;
pub const DEFAULT_MAX_AUDIT_ATTEMPTS: u32 = 3;
pub const DEFAULT_MENTION_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_WORKER_IDLE_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_MAX_STALL_NUDGES: u32 = 2;
pub const DEFAULT_STALL_NUDGE_COOLDOWN_SECS: u64 = 120;
pub const DEFAULT_ORCHESTRATION_HOT_MEMORY_BUDGET: usize = 3200;
pub const DEFAULT_CONTEXT_BUDGET_TOKENS: u64 = 100_000;

const fn default_true() -> bool {
    true
}

const fn default_one_u32() -> u32 {
    1
}

const fn default_max_rounds() -> u32 {
    DEFAULT_MAX_ROUNDS
}

const fn default_plateau_limit() -> u32 {
    DEFAULT_PLATEAU_LIMIT
}

const fn default_swarm_max_parallel() -> usize {
    DEFAULT_SWARM_MAX_PARALLEL_WORKERS
}

const fn default_max_generations() -> u32 {
    DEFAULT_MAX_GENERATIONS
}

const fn default_max_turns_per_generation() -> u32 {
    DEFAULT_MAX_TURNS_PER_GENERATION
}

const fn default_token_ratio_threshold() -> f32 {
    DEFAULT_GENERATION_TOKEN_RATIO
}

const fn default_generation_wall_clock_secs() -> u64 {
    DEFAULT_GENERATION_WALL_CLOCK_SECS
}

const fn default_no_progress_streak_limit() -> u32 {
    DEFAULT_NO_PROGRESS_STREAK_LIMIT
}

const fn default_distiller_timeout_secs() -> u64 {
    DEFAULT_DISTILLER_TIMEOUT_SECS
}

const fn default_distiller_max_tokens() -> usize {
    DEFAULT_DISTILLER_MAX_TOKENS
}

const fn default_max_audit_attempts() -> u32 {
    DEFAULT_MAX_AUDIT_ATTEMPTS
}

const fn default_mention_timeout_secs() -> u64 {
    DEFAULT_MENTION_TIMEOUT_SECS
}

const fn default_worker_idle_timeout_secs() -> u64 {
    DEFAULT_WORKER_IDLE_TIMEOUT_SECS
}

const fn default_max_stall_nudges() -> u32 {
    DEFAULT_MAX_STALL_NUDGES
}

const fn default_stall_nudge_cooldown_secs() -> u64 {
    DEFAULT_STALL_NUDGE_COOLDOWN_SECS
}

const fn default_hot_memory_budget() -> usize {
    DEFAULT_ORCHESTRATION_HOT_MEMORY_BUDGET
}

const fn default_context_budget_tokens() -> u64 {
    DEFAULT_CONTEXT_BUDGET_TOKENS
}

fn default_bus_channel() -> String {
    "general".to_string()
}

fn default_empty_object() -> serde_json::Value {
    serde_json::json!({})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationStrategy {
    Boost,
    Swarm,
    Teamwork,
}

impl OrchestrationStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boost => "boost",
            Self::Swarm => "swarm",
            Self::Teamwork => "teamwork",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationStrategyInput {
    Boost,
    Swarm,
    Teamwork,
    Goal,
}

impl OrchestrationStrategyInput {
    /// Normalizes the entry alias `Goal` into `Teamwork` with `entry_alias = Some("goal")`.
    pub const fn normalize(self) -> (OrchestrationStrategy, Option<&'static str>) {
        match self {
            Self::Boost => (OrchestrationStrategy::Boost, None),
            Self::Swarm => (OrchestrationStrategy::Swarm, None),
            Self::Teamwork => (OrchestrationStrategy::Teamwork, None),
            Self::Goal => (OrchestrationStrategy::Teamwork, Some("goal")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationRunStatus {
    Planning,
    AwaitingPlanApproval,
    Running,
    Rotating,
    Auditing,
    Paused,
    StoppedByLimit,
    Escalated,
    Completed,
    Cancelled,
}

impl OrchestrationRunStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PauseReason {
    UserRequested,
    QuotaExhausted {
        #[serde(default)]
        resume_after_epoch_secs: Option<i64>,
    },
    PendingRatchetApproval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    MaxRoundsReached,
    PlateauDetected,
    MaxGenerationsReached,
    TokenBudgetExceeded,
    WallClockBudgetExceeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    Blocked,
    Pending,
    Running,
    Auditing,
    BlockedByAudit,
    Completed,
    Escalated,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneExecutionMode {
    #[default]
    SingleWorker,
    Boost,
    Swarm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditLayer {
    DeterministicRatchet,
    SpecConformance,
    AdversarialAudit,
    Challenge,
}

impl AuditLayer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeterministicRatchet => "deterministic_ratchet",
            Self::SpecConformance => "spec_conformance",
            Self::AdversarialAudit => "adversarial_audit",
            Self::Challenge => "challenge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSnapshotRef {
    pub audited_diff_digest: String,
    #[serde(default)]
    pub audited_base_commit_sha: Option<String>,
    pub audit_config_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffKind {
    GenerationRotation,
    MilestoneCheckpoint,
    Failover,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum DistillerStatus {
    Succeeded,
    Degraded { reason: String },
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmBusKind {
    Assign,
    Progress,
    Done,
    Challenge,
    Handover,
    StallAlert,
    Escalation,
}

impl SwarmBusKind {
    pub const fn default_requires_ack(self) -> bool {
        matches!(self, Self::Assign | Self::Challenge | Self::Handover)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergePolicy {
    #[default]
    KeepBranch,
    FastForwardBase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum LandingStatus {
    KeepBranch {
        #[serde(default)]
        branch: Option<String>,
    },
    FastForwarded {
        branch: String,
        landed_commit_sha: String,
    },
    FallbackKeepBranch {
        branch: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposedRatchetStatus {
    PendingApproval,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedRatchet {
    pub id: String,
    pub run_id: String,
    #[serde(default)]
    pub milestone_id: Option<String>,
    pub proposed_by_run_id: String,
    pub ratchet: RatchetSpec,
    pub rationale: String,
    pub status: ProposedRatchetStatus,
    #[serde(default)]
    pub inbox_item_id: Option<String>,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub resolved_at: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedRatchetDraft {
    #[serde(default)]
    pub milestone_id: Option<String>,
    pub ratchet: RatchetSpec,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BudgetTopUp {
    #[serde(default)]
    pub extra_rounds: Option<u32>,
    #[serde(default)]
    pub extra_generations: Option<u32>,
    #[serde(default)]
    pub extra_audit_attempts: Option<u32>,
    #[serde(default)]
    pub extra_wall_clock_secs: Option<u64>,
    #[serde(default)]
    pub extra_tokens: Option<u64>,
}

/// Deterministic Daemon-evaluated criterion for Layer 1 audit & Goal completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CompletionCriterion {
    RatchetPass {
        ratchet_id: String,
    },
    FileExists {
        path: String,
    },
    FileMatchesRegex {
        path: String,
        pattern: String,
        #[serde(default = "default_true")]
        must_match: bool,
    },
    JsonPathEquals {
        path: String,
        pointer: String,
        expected: serde_json::Value,
    },
    BlackboardKeyPresent {
        key: String,
        #[serde(default)]
        min_version: Option<u64>,
    },
    CleanGitStatus,
    MaxDiffLines {
        max_lines: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrationConfig {
    #[serde(default = "default_one_u32")]
    pub explore_candidates: u32,
    #[serde(default = "default_max_rounds")]
    pub max_rounds: u32,
    #[serde(default = "default_plateau_limit")]
    pub plateau_limit: u32,
    #[serde(default = "default_swarm_max_parallel")]
    pub max_parallel_workers: usize,
    #[serde(default = "default_max_generations")]
    pub max_generations: u32,
    #[serde(default = "default_max_turns_per_generation")]
    pub max_turns_per_generation: u32,
    #[serde(default = "default_context_budget_tokens")]
    pub context_budget_tokens: u64,
    #[serde(default = "default_token_ratio_threshold")]
    pub token_ratio_threshold: f32,
    #[serde(default = "default_generation_wall_clock_secs")]
    pub max_generation_wall_clock_secs: u64,
    #[serde(default = "default_no_progress_streak_limit")]
    pub no_progress_streak_limit: u32,
    #[serde(default = "default_distiller_timeout_secs")]
    pub distiller_timeout_secs: u64,
    #[serde(default = "default_distiller_max_tokens")]
    pub distiller_max_tokens: usize,
    #[serde(default = "default_max_audit_attempts")]
    pub max_audit_attempts: u32,
    #[serde(default = "default_mention_timeout_secs")]
    pub mention_timeout_secs: u64,
    #[serde(default = "default_worker_idle_timeout_secs")]
    pub worker_idle_timeout_secs: u64,
    #[serde(default = "default_max_stall_nudges")]
    pub max_stall_nudges: u32,
    #[serde(default = "default_stall_nudge_cooldown_secs")]
    pub stall_nudge_cooldown_secs: u64,
    #[serde(default = "default_hot_memory_budget")]
    pub hot_memory_budget: usize,
    #[serde(default)]
    pub auto_decompose: bool,
    #[serde(default)]
    pub require_plan_approval: bool,
    #[serde(default)]
    pub allow_test_modification: bool,
    #[serde(default)]
    pub protected_paths: Vec<String>,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub required_audit_layers: Option<Vec<AuditLayer>>,
    #[serde(default)]
    pub merge_policy: MergePolicy,
    #[serde(default)]
    pub max_total_tokens: Option<u64>,
    #[serde(default)]
    pub max_total_wall_clock_secs: Option<u64>,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            explore_candidates: DEFAULT_EXPLORE_CANDIDATES,
            max_rounds: DEFAULT_MAX_ROUNDS,
            plateau_limit: DEFAULT_PLATEAU_LIMIT,
            max_parallel_workers: DEFAULT_SWARM_MAX_PARALLEL_WORKERS,
            max_generations: DEFAULT_MAX_GENERATIONS,
            max_turns_per_generation: DEFAULT_MAX_TURNS_PER_GENERATION,
            context_budget_tokens: DEFAULT_CONTEXT_BUDGET_TOKENS,
            token_ratio_threshold: DEFAULT_GENERATION_TOKEN_RATIO,
            max_generation_wall_clock_secs: DEFAULT_GENERATION_WALL_CLOCK_SECS,
            no_progress_streak_limit: DEFAULT_NO_PROGRESS_STREAK_LIMIT,
            distiller_timeout_secs: DEFAULT_DISTILLER_TIMEOUT_SECS,
            distiller_max_tokens: DEFAULT_DISTILLER_MAX_TOKENS,
            max_audit_attempts: DEFAULT_MAX_AUDIT_ATTEMPTS,
            mention_timeout_secs: DEFAULT_MENTION_TIMEOUT_SECS,
            worker_idle_timeout_secs: DEFAULT_WORKER_IDLE_TIMEOUT_SECS,
            max_stall_nudges: DEFAULT_MAX_STALL_NUDGES,
            stall_nudge_cooldown_secs: DEFAULT_STALL_NUDGE_COOLDOWN_SECS,
            hot_memory_budget: DEFAULT_ORCHESTRATION_HOT_MEMORY_BUDGET,
            auto_decompose: false,
            require_plan_approval: false,
            allow_test_modification: false,
            protected_paths: Vec::new(),
            write_allowlist: Vec::new(),
            required_audit_layers: None,
            merge_policy: MergePolicy::KeepBranch,
            max_total_tokens: None,
            max_total_wall_clock_secs: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmTaskSpec {
    pub local_task_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub lane: RiskLane,
    #[serde(default)]
    pub ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    pub criteria: Vec<CompletionCriterion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneSpec {
    pub id: String,
    #[serde(default)]
    pub seq_order: u32,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub execution_mode: MilestoneExecutionMode,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub protected_paths: Vec<String>,
    #[serde(default)]
    pub allow_test_modification: bool,
    #[serde(default)]
    pub required_audit_layers: Option<Vec<AuditLayer>>,
    #[serde(default)]
    pub criteria: Vec<CompletionCriterion>,
    #[serde(default)]
    pub ratchet_ids: Vec<String>,
    #[serde(default)]
    pub inline_ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    pub swarm_tasks: Vec<SwarmTaskSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneRecord {
    pub run_id: String,
    pub id: String,
    pub seq_order: u32,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub execution_mode: MilestoneExecutionMode,
    #[serde(default = "default_task_scope")]
    pub scope: String,
    #[serde(default)]
    pub write_allowlist: Vec<String>,
    #[serde(default)]
    pub protected_paths: Vec<String>,
    #[serde(default)]
    pub allow_test_modification: bool,
    #[serde(default)]
    pub required_audit_layers: Vec<AuditLayer>,
    #[serde(default)]
    pub criteria: Vec<CompletionCriterion>,
    #[serde(default)]
    pub ratchet_ids: Vec<String>,
    pub status: MilestoneStatus,
    #[serde(default)]
    pub audit_attempts: u32,
    #[serde(default)]
    pub audit_base_commit_sha: Option<String>,
    #[serde(default)]
    pub checkpoint_commit_sha: Option<String>,
    #[serde(default)]
    pub worktree_path: Option<PathBuf>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrationStartSpec {
    pub project_id: String,
    pub strategy: OrchestrationStrategyInput,
    pub objective: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub spec_key: Option<String>,
    #[serde(default)]
    pub criteria: Vec<CompletionCriterion>,
    #[serde(default)]
    pub inline_ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    pub milestones: Vec<MilestoneSpec>,
    #[serde(default)]
    pub swarm_tasks: Vec<SwarmTaskSpec>,
    #[serde(default)]
    pub config: OrchestrationConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestrationGenerationRecord {
    pub run_id: String,
    pub generation: u32,
    #[serde(default)]
    pub milestone_id: Option<String>,
    pub trigger_reason: String,
    #[serde(default)]
    pub turns_executed: u32,
    #[serde(default)]
    pub no_progress_streak: u32,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    pub started_at: i64,
    #[serde(default)]
    pub ended_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointCommit {
    pub milestone_id: String,
    pub commit_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatchetLedgerEntry {
    pub id: String,
    pub kind: String,
    pub passed: bool,
    pub summary: String,
    pub verified_by_daemon: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSummaryRef {
    pub milestone_scope: String,
    pub audit_attempt: u32,
    pub layer: AuditLayer,
    pub approved: bool,
    pub open_blockers: usize,
    pub diff_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicTruthLayer {
    pub format_version: u32,
    pub run_id: String,
    pub generation_from: u32,
    pub generation_to: u32,
    pub handoff_kind: HandoffKind,
    pub immutable_goal: String,
    #[serde(default)]
    pub hard_constraints: Vec<String>,
    #[serde(default)]
    pub completed_milestone_ids: BTreeSet<String>,
    #[serde(default)]
    pub completed_task_ids: BTreeSet<String>,
    #[serde(default)]
    pub remaining_milestone_ids: BTreeSet<String>,
    #[serde(default)]
    pub remaining_task_ids: BTreeSet<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_commit_sha: Option<String>,
    #[serde(default)]
    pub head_commit_sha: Option<String>,
    #[serde(default)]
    pub checkpoint_commits: Vec<CheckpointCommit>,
    #[serde(default)]
    pub git_diff_stat: String,
    #[serde(default)]
    pub diff_digest: String,
    #[serde(default)]
    pub ratchet_ledger: Vec<RatchetLedgerEntry>,
    #[serde(default)]
    pub audit_ledger: Vec<AuditSummaryRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DistilledContextLayer {
    #[serde(default)]
    pub key_decisions: Vec<String>,
    #[serde(default)]
    pub dead_ends: Vec<String>,
    #[serde(default)]
    pub open_risks: Vec<String>,
    #[serde(default)]
    pub recommended_next_action: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationHandoff {
    pub id: String,
    pub run_id: String,
    pub generation_from: u32,
    pub generation_to: u32,
    pub handoff_kind: HandoffKind,
    pub format_version: u32,
    pub truth: DeterministicTruthLayer,
    pub truth_sha256: String,
    #[serde(default)]
    pub distilled: Option<DistilledContextLayer>,
    pub distiller_status: DistillerStatus,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditVerdict {
    pub id: String,
    pub run_id: String,
    pub milestone_scope: String,
    pub audit_attempt: u32,
    pub layer: AuditLayer,
    pub snapshot: AuditSnapshotRef,
    #[serde(default)]
    pub superseded: bool,
    #[serde(default)]
    pub auditor_run_id: Option<String>,
    #[serde(default)]
    pub auditor_engine: Option<EngineKind>,
    pub approved: bool,
    #[serde(default)]
    pub winner_candidate: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    #[serde(default = "default_empty_object")]
    pub evidence_json: serde_json::Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanProposal {
    #[serde(default)]
    pub milestones: Vec<MilestoneSpec>,
    #[serde(default)]
    pub proposed_ratchets: Vec<ProposedRatchetDraft>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmBusAck {
    pub actor_id: String,
    pub acked_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmBusMessage {
    pub run_id: String,
    pub seq: u64,
    #[serde(default = "default_bus_channel")]
    pub channel: String,
    pub sender_id: String,
    pub kind: SwarmBusKind,
    pub content: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub reply_to_seq: Option<u64>,
    #[serde(default)]
    pub requires_ack: bool,
    #[serde(default)]
    pub acked_by: Vec<SwarmBusAck>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmStallRecord {
    pub fingerprint: String,
    pub run_id: String,
    pub stall_kind: String,
    pub target_id: String,
    pub trigger_ref: String,
    #[serde(default)]
    pub nudge_count: u32,
    #[serde(default)]
    pub last_nudged_at: Option<i64>,
    #[serde(default)]
    pub escalated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestrationRunSummary {
    pub id: String,
    pub project_id: String,
    pub strategy: OrchestrationStrategy,
    #[serde(default)]
    pub entry_alias: Option<String>,
    pub objective: String,
    pub status: OrchestrationRunStatus,
    #[serde(default)]
    pub paused_from_status: Option<OrchestrationRunStatus>,
    #[serde(default)]
    pub pause_reason: Option<PauseReason>,
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub landing_status: Option<LandingStatus>,
    #[serde(default)]
    pub current_round: u32,
    pub current_generation: u32,
    #[serde(default)]
    pub milestones_completed: u32,
    #[serde(default)]
    pub milestones_total: u32,
    #[serde(default)]
    pub total_input_tokens: u64,
    #[serde(default)]
    pub total_output_tokens: u64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrchestrationRunDetail {
    pub summary: OrchestrationRunSummary,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub paused_cursor_json: Option<serde_json::Value>,
    #[serde(default = "default_one_u32")]
    pub audit_config_version: u32,
    pub config: OrchestrationConfig,
    #[serde(default)]
    pub base_commit_sha: Option<String>,
    #[serde(default)]
    pub best_verified_commit_sha: Option<String>,
    #[serde(default)]
    pub consecutive_plateau_rounds: u32,
    #[serde(default)]
    pub last_diff_digest: Option<String>,
    #[serde(default)]
    pub external_artifacts_dir: Option<PathBuf>,
    #[serde(default)]
    pub milestones: Vec<MilestoneRecord>,
    #[serde(default)]
    pub generations: Vec<OrchestrationGenerationRecord>,
    #[serde(default)]
    pub latest_handoff: Option<GenerationHandoff>,
    #[serde(default)]
    pub audit_verdicts: Vec<AuditVerdict>,
    #[serde(default)]
    pub proposed_ratchets: Vec<ProposedRatchet>,
    #[serde(default)]
    pub worker_runs: Vec<WorkerRunRecord>,
}
