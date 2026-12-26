use swarmoo_core::PowEvidence;

use crate::{estimate_tokens, truncate_to_tokens};

pub const DEFAULT_ROTATION_THRESHOLD: f32 = 0.60;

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
