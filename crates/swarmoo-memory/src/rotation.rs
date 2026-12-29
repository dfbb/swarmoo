use swarmoo_core::{
    DEFAULT_GENERATION_TOKEN_RATIO, DEFAULT_GENERATION_WALL_CLOCK_SECS,
    DEFAULT_MAX_TURNS_PER_GENERATION, DEFAULT_NO_PROGRESS_STREAK_LIMIT, OrchestrationConfig,
    PowEvidence,
};

use crate::{estimate_tokens, truncate_to_tokens};

pub const DEFAULT_ROTATION_THRESHOLD: f32 = 0.60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationRotationTrigger {
    TokenRatioThreshold,
    TurnLimit,
    WallClockWindow,
    MilestoneComplete,
    ManualRotate,
    NoProgressStall,
}

impl GenerationRotationTrigger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TokenRatioThreshold => "token_ratio_threshold",
            Self::TurnLimit => "turn_limit",
            Self::WallClockWindow => "wall_clock_window",
            Self::MilestoneComplete => "milestone_complete",
            Self::ManualRotate => "manual_rotate",
            Self::NoProgressStall => "no_progress_stall",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenerationRotationPolicy {
    pub token_ratio_threshold: f32,
    pub max_turns_per_generation: u32,
    pub max_generation_wall_clock_secs: u64,
    pub no_progress_streak_limit: u32,
}

impl Default for GenerationRotationPolicy {
    fn default() -> Self {
        Self {
            token_ratio_threshold: DEFAULT_GENERATION_TOKEN_RATIO,
            max_turns_per_generation: DEFAULT_MAX_TURNS_PER_GENERATION,
            max_generation_wall_clock_secs: DEFAULT_GENERATION_WALL_CLOCK_SECS,
            no_progress_streak_limit: DEFAULT_NO_PROGRESS_STREAK_LIMIT,
        }
    }
}

impl From<&OrchestrationConfig> for GenerationRotationPolicy {
    fn from(config: &OrchestrationConfig) -> Self {
        Self {
            token_ratio_threshold: config.token_ratio_threshold,
            max_turns_per_generation: config.max_turns_per_generation,
            max_generation_wall_clock_secs: config.max_generation_wall_clock_secs,
            no_progress_streak_limit: config.no_progress_streak_limit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenerationRotationInput {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub context_budget_tokens: u64,
    pub turns_executed: u32,
    pub started_at_secs: i64,
    pub now_secs: i64,
    pub milestone_complete: bool,
    pub has_remaining_milestones: bool,
    pub manual_rotate: bool,
    pub no_progress_streak: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GenerationRotationDecision {
    pub should_rotate: bool,
    pub usage_ratio: f32,
    pub trigger: Option<GenerationRotationTrigger>,
}

/// Deterministic 6-trigger evaluator for **Context Generation** rotation.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RotationEvaluator {
    policy: GenerationRotationPolicy,
}

impl RotationEvaluator {
    pub const fn new(policy: GenerationRotationPolicy) -> Self {
        Self { policy }
    }

    pub const fn policy(&self) -> GenerationRotationPolicy {
        self.policy
    }

    pub fn evaluate(&self, input: &GenerationRotationInput) -> GenerationRotationDecision {
        let total_tokens = input.input_tokens.saturating_add(input.output_tokens);
        let usage_ratio = if input.context_budget_tokens == 0 {
            0.0
        } else {
            (total_tokens as f64 / input.context_budget_tokens as f64) as f32
        };

        let trigger = if input.manual_rotate {
            Some(GenerationRotationTrigger::ManualRotate)
        } else if input.milestone_complete && input.has_remaining_milestones {
            Some(GenerationRotationTrigger::MilestoneComplete)
        } else if self.policy.no_progress_streak_limit > 0
            && input.no_progress_streak >= self.policy.no_progress_streak_limit
        {
            Some(GenerationRotationTrigger::NoProgressStall)
        } else if input.context_budget_tokens > 0
            && usage_ratio >= self.policy.token_ratio_threshold
        {
            Some(GenerationRotationTrigger::TokenRatioThreshold)
        } else if self.policy.max_turns_per_generation > 0
            && input.turns_executed >= self.policy.max_turns_per_generation
        {
            Some(GenerationRotationTrigger::TurnLimit)
        } else if self.policy.max_generation_wall_clock_secs > 0
            && input.now_secs.saturating_sub(input.started_at_secs)
                >= self.policy.max_generation_wall_clock_secs as i64
        {
            Some(GenerationRotationTrigger::WallClockWindow)
        } else {
            None
        };

        GenerationRotationDecision {
            should_rotate: trigger.is_some(),
            usage_ratio,
            trigger,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationReason {
    BudgetThreshold,
    MilestoneComplete,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RotationDecision {
    pub should_rotate: bool,
    pub usage_ratio: f32,
    pub reason: Option<RotationReason>,
}

/// Evaluates whether a Bot session should rotate to a fresh PTY with `handoff.md`.
pub fn evaluate_rotation(
    used_tokens: usize,
    budget_tokens: usize,
    threshold: f32,
    milestone_complete: bool,
) -> RotationDecision {
    let usage_ratio = if budget_tokens == 0 {
        0.0
    } else {
        used_tokens as f32 / budget_tokens as f32
    };
    if milestone_complete {
        return RotationDecision {
            should_rotate: true,
            usage_ratio,
            reason: Some(RotationReason::MilestoneComplete),
        };
    }
    if budget_tokens > 0 && usage_ratio >= threshold {
        return RotationDecision {
            should_rotate: true,
            usage_ratio,
            reason: Some(RotationReason::BudgetThreshold),
        };
    }
    RotationDecision {
        should_rotate: false,
        usage_ratio,
        reason: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubSessionSummary {
    pub job_name: String,
    pub outcome: String,
    pub verified_facts: Vec<String>,
    pub next_action: Option<String>,
}

/// Formats a bounded summary for short-lived isolated automation sub-sessions.
pub fn format_sub_session_summary(summary: &SubSessionSummary, max_tokens: usize) -> String {
    if max_tokens == 0 {
        return String::new();
    }
    let mut out = format!("Job: {}\nOutcome: {}", summary.job_name, summary.outcome);
    if let Some(next) = &summary.next_action {
        let line = format!("\nNext: {next}");
        if estimate_tokens(&out) + estimate_tokens(&line) <= max_tokens {
            out.push_str(&line);
        }
    }
    for fact in &summary.verified_facts {
        let line = format!("\n- {}", fact.trim());
        if estimate_tokens(&out) + estimate_tokens(&line) > max_tokens {
            break;
        }
        out.push_str(&line);
    }
    truncate_to_tokens(&out, max_tokens)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct HandoffInput {
    pub task_id: Option<String>,
    pub goals: Vec<String>,
    pub verified_progress: Vec<String>,
    pub pow_evidence: Option<PowEvidence>,
    pub remaining_work: Vec<String>,
    pub key_paths: Vec<String>,
}

/// Builds structured `handoff.md` content in memory without touching repository files.
pub fn build_handoff_md(input: &HandoffInput) -> String {
    let mut out = match input.task_id.as_deref() {
        Some(id) if !id.is_empty() => format!("# Handoff ({id})"),
        _ => "# Handoff".to_owned(),
    };

    push_bullets(&mut out, "Goals", &input.goals);
    push_bullets(&mut out, "Verified Progress", &input.verified_progress);

    if let Some(pow) = &input.pow_evidence {
        out.push_str("\n\n## Proof of Work");
        for cmd in &pow.commands {
            out.push_str(&format!(
                "\n- {} (exit {}): {}",
                cmd.command, cmd.exit_code, cmd.summary
            ));
        }
        if !pow.diff_stat.trim().is_empty() {
            out.push_str(&format!("\n- Diff: {}", pow.diff_stat.trim()));
        }
        if let Some(notes) = pow.notes.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("\n- Notes: {}", notes.trim()));
        }
    }

    push_bullets(&mut out, "Remaining Work", &input.remaining_work);
    push_bullets(&mut out, "Key Paths", &input.key_paths);
    out.push('\n');
    out
}

fn push_bullets(out: &mut String, title: &str, items: &[String]) {
    let non_empty: Vec<&str> = items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        return;
    }
    out.push_str(&format!("\n\n## {title}"));
    for item in non_empty {
        out.push_str(&format!("\n- {item}"));
    }
}
