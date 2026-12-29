use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use swarmoo_core::{
    AuditSummaryRef, AuditVerdict, CheckpointCommit, DeterministicTruthLayer,
    DistilledContextLayer, DistillerStatus, GenerationHandoff, HandoffKind, MilestoneRecord,
    RatchetLedgerEntry, contains_unredacted_secret, redact_host_paths, redact_secrets,
};
use thiserror::Error;

use crate::{MemoryError, Result as MemResult, estimate_tokens, truncate_to_tokens};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub const HANDOFF_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_HARD_CONSTRAINT: &str =
    "Preserve all declared write_allowlist, protected_paths, and passing Ratchets";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HandoffValidationError {
    #[error("secret detected in handoff input field `{field}`")]
    SecretDetected { field: String },
    #[error("immutable goal must not be empty")]
    EmptyGoal,
    #[error("handoff run_id mismatch: expected `{expected}`, got `{actual}`")]
    RunIdMismatch { expected: String, actual: String },
    #[error("handoff generation mismatch: expected {expected}, got {actual}")]
    GenerationMismatch { expected: u32, actual: u32 },
    #[error("handoff envelope mismatch on `{field}`")]
    EnvelopeMismatch { field: &'static str },
    #[error("handoff truth_sha256 mismatch: expected `{expected}`, got `{actual}`")]
    HashMismatch { expected: String, actual: String },
    #[error("handoff completed {scope} set does not match authoritative state")]
    CompletedSetMismatch { scope: &'static str },
    #[error("handoff {scope} completed and remaining sets overlap: {overlapping:?}")]
    OverlapViolation {
        scope: &'static str,
        overlapping: Vec<String>,
    },
    #[error("handoff {scope} partition is incomplete or contains unknown IDs")]
    PartitionIncomplete { scope: &'static str },
    #[error("handoff constraints missing or mismatched: {reason}")]
    ConstraintsMissing { reason: String },
}

impl HandoffValidationError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::SecretDetected { .. } => "secret_detected_in_input",
            Self::EmptyGoal => "handoff_constraints_missing",
            Self::RunIdMismatch { .. }
            | Self::GenerationMismatch { .. }
            | Self::EnvelopeMismatch { .. } => "handoff_validation_failed",
            Self::HashMismatch { .. } => "handoff_hash_mismatch",
            Self::CompletedSetMismatch { .. } => "handoff_completed_set_mismatch",
            Self::OverlapViolation { .. } => "handoff_overlap_violation",
            Self::PartitionIncomplete { .. } => "handoff_partition_incomplete",
            Self::ConstraintsMissing { .. } => "handoff_constraints_missing",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffBuildInput {
    pub id: String,
    pub run_id: String,
    pub generation_from: u32,
    pub generation_to: u32,
    pub handoff_kind: HandoffKind,
    pub created_at: i64,
    pub immutable_goal: String,
    pub hard_constraints: Vec<String>,
    pub completed_milestone_ids: BTreeSet<String>,
    pub completed_task_ids: BTreeSet<String>,
    pub remaining_milestone_ids: BTreeSet<String>,
    pub remaining_task_ids: BTreeSet<String>,
    pub branch: Option<String>,
    pub base_commit_sha: Option<String>,
    pub head_commit_sha: Option<String>,
    pub checkpoint_commits: Vec<CheckpointCommit>,
    pub git_diff_stat: String,
    pub diff_digest: String,
    pub ratchet_ledger: Vec<RatchetLedgerEntry>,
    pub audit_ledger: Vec<AuditSummaryRef>,
    pub raw_distilled: Option<DistilledContextLayer>,
    pub distiller_status: DistillerStatus,
    pub distiller_max_tokens: usize,
}

pub struct HandoffBuilder;

impl HandoffBuilder {
    /// Builds a Dual-Layer `GenerationHandoff` separating immutable Daemon Layer A
    /// (`DeterministicTruthLayer`) from secret-redacted, token-clamped Layer B
    /// (`DistilledContextLayer`).
    pub fn build(input: HandoffBuildInput) -> Result<GenerationHandoff, HandoffValidationError> {
        let goal = input.immutable_goal.trim().to_owned();
        if goal.is_empty() {
            return Err(HandoffValidationError::EmptyGoal);
        }
        if contains_unredacted_secret(&goal) {
            return Err(HandoffValidationError::SecretDetected {
                field: "immutable_goal".to_owned(),
            });
        }

        let mut hard_constraints = Vec::new();
        for (idx, raw) in input.hard_constraints.iter().enumerate() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if contains_unredacted_secret(trimmed) {
                return Err(HandoffValidationError::SecretDetected {
                    field: format!("hard_constraints[{idx}]"),
                });
            }
            hard_constraints.push(trimmed.to_owned());
        }
        if hard_constraints.is_empty() {
            hard_constraints.push(DEFAULT_HARD_CONSTRAINT.to_owned());
        }

        let ratchet_ledger = input
            .ratchet_ledger
            .into_iter()
            .map(|mut entry| {
                entry.summary = redact_host_paths(&redact_secrets(&entry.summary));
                entry
            })
            .collect();

        let truth = DeterministicTruthLayer {
            format_version: HANDOFF_FORMAT_VERSION,
            run_id: input.run_id.clone(),
            generation_from: input.generation_from,
            generation_to: input.generation_to,
            handoff_kind: input.handoff_kind,
            immutable_goal: goal,
            hard_constraints,
            completed_milestone_ids: input.completed_milestone_ids,
            completed_task_ids: input.completed_task_ids,
            remaining_milestone_ids: input.remaining_milestone_ids,
            remaining_task_ids: input.remaining_task_ids,
            branch: input.branch,
            base_commit_sha: input.base_commit_sha,
            head_commit_sha: input.head_commit_sha,
            checkpoint_commits: input.checkpoint_commits,
            git_diff_stat: redact_host_paths(&redact_secrets(&input.git_diff_stat)),
            diff_digest: input.diff_digest,
            ratchet_ledger,
            audit_ledger: input.audit_ledger,
        };

        let truth_sha256 = compute_truth_sha256(&truth);

        let (distiller_status, distilled) = match input.distiller_status {
            DistillerStatus::Succeeded => (
                DistillerStatus::Succeeded,
                input
                    .raw_distilled
                    .map(|layer| scrub_and_bound_distilled(layer, input.distiller_max_tokens)),
            ),
            DistillerStatus::Degraded { reason } => (
                DistillerStatus::Degraded {
                    reason: redact_host_paths(&redact_secrets(&reason)),
                },
                None,
            ),
            DistillerStatus::Skipped => (DistillerStatus::Skipped, None),
        };

        Ok(GenerationHandoff {
            id: input.id,
            run_id: input.run_id,
            generation_from: input.generation_from,
            generation_to: input.generation_to,
            handoff_kind: input.handoff_kind,
            format_version: HANDOFF_FORMAT_VERSION,
            truth,
            truth_sha256,
            distilled,
            distiller_status,
            created_at: input.created_at,
        })
    }
}

fn scrub_prose(text: &str) -> String {
    redact_host_paths(&redact_secrets(text.trim()))
}

fn scrub_and_bound_distilled(
    layer: DistilledContextLayer,
    max_tokens: usize,
) -> DistilledContextLayer {
    if max_tokens == 0 {
        return DistilledContextLayer::default();
    }
    let mut remaining = max_tokens;
    let take_bounded = |text: &str, rem: &mut usize| -> Option<String> {
        let scrubbed = scrub_prose(text);
        if scrubbed.is_empty() || *rem == 0 {
            return None;
        }
        // Reserve 1 token slack for inter-field separators when joining prose.
        let item = truncate_to_tokens(&scrubbed, *rem);
        if item.is_empty() {
            return None;
        }
        let cost = estimate_tokens(&item);
        *rem = rem.saturating_sub(cost.saturating_add(1));
        Some(item)
    };

    let recommended_next_action = layer
        .recommended_next_action
        .as_deref()
        .and_then(|s| take_bounded(s, &mut remaining));

    let mut key_decisions = Vec::new();
    for item in &layer.key_decisions {
        if let Some(bounded) = take_bounded(item, &mut remaining) {
            key_decisions.push(bounded);
        } else if remaining == 0 {
            break;
        }
    }

    let mut dead_ends = Vec::new();
    for item in &layer.dead_ends {
        if let Some(bounded) = take_bounded(item, &mut remaining) {
            dead_ends.push(bounded);
        } else if remaining == 0 {
            break;
        }
    }

    let mut open_risks = Vec::new();
    for item in &layer.open_risks {
        if let Some(bounded) = take_bounded(item, &mut remaining) {
            open_risks.push(bounded);
        } else if remaining == 0 {
            break;
        }
    }

    DistilledContextLayer {
        key_decisions,
        dead_ends,
        open_risks,
        recommended_next_action,
    }
}

/// Authoritative live SQLite state snapshot checked at generation-entry transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDbHandoffState {
    pub run_id: String,
    pub expected_generation: u32,
    pub objective: String,
    pub persisted_constraints: Vec<String>,
    pub completed_milestone_ids: BTreeSet<String>,
    pub all_non_cancelled_milestone_ids: BTreeSet<String>,
    pub completed_task_ids: BTreeSet<String>,
    pub all_non_cancelled_task_ids: BTreeSet<String>,
}

/// Strict pre-resume validation fence verifying run/generation binding, canonical
/// `truth_sha256`, complete disjoint milestone/task partitions, preserved goal and
/// constraints, and zero unredacted secrets in Layer B / free-text fields.
pub fn validate_handoff_for_resume(
    handoff: &GenerationHandoff,
    live_db: &LiveDbHandoffState,
) -> Result<(), HandoffValidationError> {
    if handoff.run_id != live_db.run_id || handoff.truth.run_id != live_db.run_id {
        let actual = if handoff.run_id != live_db.run_id {
            handoff.run_id.clone()
        } else {
            handoff.truth.run_id.clone()
        };
        return Err(HandoffValidationError::RunIdMismatch {
            expected: live_db.run_id.clone(),
            actual,
        });
    }
    if handoff.generation_to != live_db.expected_generation
        || handoff.truth.generation_to != live_db.expected_generation
    {
        let actual = if handoff.generation_to != live_db.expected_generation {
            handoff.generation_to
        } else {
            handoff.truth.generation_to
        };
        return Err(HandoffValidationError::GenerationMismatch {
            expected: live_db.expected_generation,
            actual,
        });
    }
    if handoff.generation_from != handoff.truth.generation_from {
        return Err(HandoffValidationError::EnvelopeMismatch {
            field: "generation_from",
        });
    }
    if handoff.handoff_kind != handoff.truth.handoff_kind {
        return Err(HandoffValidationError::EnvelopeMismatch {
            field: "handoff_kind",
        });
    }
    if handoff.format_version != handoff.truth.format_version {
        return Err(HandoffValidationError::EnvelopeMismatch {
            field: "format_version",
        });
    }

    let computed = compute_truth_sha256(&handoff.truth);
    if handoff.truth_sha256 != computed {
        return Err(HandoffValidationError::HashMismatch {
            expected: computed,
            actual: handoff.truth_sha256.clone(),
        });
    }

    check_partition(
        "milestones",
        &handoff.truth.completed_milestone_ids,
        &handoff.truth.remaining_milestone_ids,
        &live_db.completed_milestone_ids,
        &live_db.all_non_cancelled_milestone_ids,
    )?;
    check_partition(
        "tasks",
        &handoff.truth.completed_task_ids,
        &handoff.truth.remaining_task_ids,
        &live_db.completed_task_ids,
        &live_db.all_non_cancelled_task_ids,
    )?;

    let goal = handoff.truth.immutable_goal.trim();
    if goal.is_empty() || goal != live_db.objective.trim() {
        return Err(HandoffValidationError::ConstraintsMissing {
            reason: "immutable_goal is empty or does not match run objective".to_owned(),
        });
    }
    if handoff.truth.hard_constraints.is_empty() {
        return Err(HandoffValidationError::ConstraintsMissing {
            reason: "hard_constraints must not be empty".to_owned(),
        });
    }
    let present: BTreeSet<&str> = handoff
        .truth
        .hard_constraints
        .iter()
        .map(|s| s.trim())
        .collect();
    for required in &live_db.persisted_constraints {
        let req = required.trim();
        if !req.is_empty() && !present.contains(req) {
            return Err(HandoffValidationError::ConstraintsMissing {
                reason: format!("missing persisted constraint: {req}"),
            });
        }
    }

    check_no_secret("truth.immutable_goal", &handoff.truth.immutable_goal)?;
    for (idx, c) in handoff.truth.hard_constraints.iter().enumerate() {
        check_no_secret(&format!("truth.hard_constraints[{idx}]"), c)?;
    }
    check_no_secret("truth.git_diff_stat", &handoff.truth.git_diff_stat)?;
    for (idx, r) in handoff.truth.ratchet_ledger.iter().enumerate() {
        check_no_secret(&format!("truth.ratchet_ledger[{idx}].summary"), &r.summary)?;
    }
    if let DistillerStatus::Degraded { reason } = &handoff.distiller_status {
        check_no_secret("distiller_status.reason", reason)?;
    }
    if let Some(distilled) = &handoff.distilled {
        for (idx, s) in distilled.key_decisions.iter().enumerate() {
            check_no_secret(&format!("distilled.key_decisions[{idx}]"), s)?;
        }
        for (idx, s) in distilled.dead_ends.iter().enumerate() {
            check_no_secret(&format!("distilled.dead_ends[{idx}]"), s)?;
        }
        for (idx, s) in distilled.open_risks.iter().enumerate() {
            check_no_secret(&format!("distilled.open_risks[{idx}]"), s)?;
        }
        if let Some(next) = &distilled.recommended_next_action {
            check_no_secret("distilled.recommended_next_action", next)?;
        }
    }

    Ok(())
}

fn check_partition(
    scope: &'static str,
    completed: &BTreeSet<String>,
    remaining: &BTreeSet<String>,
    db_completed: &BTreeSet<String>,
    db_all_non_cancelled: &BTreeSet<String>,
) -> Result<(), HandoffValidationError> {
    if completed != db_completed {
        return Err(HandoffValidationError::CompletedSetMismatch { scope });
    }
    let overlapping: Vec<String> = completed.intersection(remaining).cloned().collect();
    if !overlapping.is_empty() {
        return Err(HandoffValidationError::OverlapViolation { scope, overlapping });
    }
    let union: BTreeSet<&String> = completed.union(remaining).collect();
    let expected: BTreeSet<&String> = db_all_non_cancelled.iter().collect();
    if union != expected {
        return Err(HandoffValidationError::PartitionIncomplete { scope });
    }
    Ok(())
}

fn check_no_secret(field: &str, text: &str) -> Result<(), HandoffValidationError> {
    if contains_unredacted_secret(text) {
        return Err(HandoffValidationError::SecretDetected {
            field: field.to_owned(),
        });
    }
    Ok(())
}

/// Computes the canonical sorted-key JSON SHA-256 hex digest of Layer A.
pub fn compute_truth_sha256(truth: &DeterministicTruthLayer) -> String {
    let value = serde_json::to_value(truth).expect("DeterministicTruthLayer serializes to JSON");
    let canonical = canonical_json_bytes(&value);
    sha256_hex(&canonical)
}

fn sort_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), sort_json_value(v));
            }
            let out: serde_json::Map<String, Value> = sorted.into_iter().collect();
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_json_value).collect()),
        other => other.clone(),
    }
}

fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let sorted = sort_json_value(value);
    serde_json::to_vec(&sorted).expect("canonical JSON serialization succeeds")
}

/// Pure-Rust FIPS 180-4 SHA-256 digest returned as lowercase 64-char hex.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        let _ = write!(&mut hex, "{word:08x}");
    }
    hex
}

fn handoff_kind_str(kind: HandoffKind) -> &'static str {
    match kind {
        HandoffKind::GenerationRotation => "generation_rotation",
        HandoffKind::MilestoneCheckpoint => "milestone_checkpoint",
        HandoffKind::Failover => "failover",
    }
}

fn format_id_set(ids: &BTreeSet<String>) -> String {
    if ids.is_empty() {
        "none".to_owned()
    } else {
        ids.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
    }
}

/// Renders a `GenerationHandoff` deterministically into Markdown on demand
/// without persisting duplicate `rendered_md` blobs in SQLite.
pub fn render_handoff_md(handoff: &GenerationHandoff) -> String {
    let t = &handoff.truth;
    let mut out = String::new();
    let _ = writeln!(out, "# Generation Handoff — {}", handoff.id);
    let _ = writeln!(out, "- run_id: {}", handoff.run_id);
    let _ = writeln!(
        out,
        "- generation: {} -> {}",
        handoff.generation_from, handoff.generation_to
    );
    let _ = writeln!(out, "- handoff_kind: {}", handoff_kind_str(handoff.handoff_kind));
    let _ = writeln!(out, "- format_version: {}", handoff.format_version);
    let _ = writeln!(out, "- truth_sha256: {}", handoff.truth_sha256);
    let _ = writeln!(out, "- created_at: {}", handoff.created_at);

    out.push_str("\n## Layer A: Deterministic Truth\n");
    let _ = writeln!(out, "- immutable_goal: {}", t.immutable_goal);
    out.push_str("- hard_constraints:\n");
    for c in &t.hard_constraints {
        let _ = writeln!(out, "  - {c}");
    }
    let _ = writeln!(
        out,
        "- completed_milestones ({}): {}",
        t.completed_milestone_ids.len(),
        format_id_set(&t.completed_milestone_ids)
    );
    let _ = writeln!(
        out,
        "- remaining_milestones ({}): {}",
        t.remaining_milestone_ids.len(),
        format_id_set(&t.remaining_milestone_ids)
    );
    let _ = writeln!(
        out,
        "- completed_tasks ({}): {}",
        t.completed_task_ids.len(),
        format_id_set(&t.completed_task_ids)
    );
    let _ = writeln!(
        out,
        "- remaining_tasks ({}): {}",
        t.remaining_task_ids.len(),
        format_id_set(&t.remaining_task_ids)
    );

    if t.branch.is_none() && t.base_commit_sha.is_none() && t.head_commit_sha.is_none() {
        out.push_str("- git: non-Git project\n");
    } else {
        if let Some(branch) = &t.branch {
            let _ = writeln!(out, "- branch: {branch}");
        }
        if let Some(base) = &t.base_commit_sha {
            let _ = writeln!(out, "- base_commit_sha: {base}");
        }
        if let Some(head) = &t.head_commit_sha {
            let _ = writeln!(out, "- head_commit_sha: {head}");
        }
    }
    if !t.checkpoint_commits.is_empty() {
        out.push_str("- checkpoint_commits:\n");
        for cp in &t.checkpoint_commits {
            let _ = writeln!(out, "  - {}: {}", cp.milestone_id, cp.commit_sha);
        }
    }
    if !t.diff_digest.is_empty() {
        let _ = writeln!(out, "- diff_digest: {}", t.diff_digest);
    }
    if !t.git_diff_stat.trim().is_empty() {
        let _ = writeln!(out, "- git_diff_stat: {}", t.git_diff_stat.trim());
    }
    if !t.ratchet_ledger.is_empty() {
        out.push_str("- ratchet_ledger:\n");
        for r in &t.ratchet_ledger {
            let _ = writeln!(
                out,
                "  - {} ({}, passed={}, daemon={}): {}",
                r.id, r.kind, r.passed, r.verified_by_daemon, r.summary
            );
        }
    }
    if !t.audit_ledger.is_empty() {
        out.push_str("- audit_ledger:\n");
        for a in &t.audit_ledger {
            let _ = writeln!(
                out,
                "  - {} attempt {} {} (approved={}, blockers={}, diff={})",
                a.milestone_scope,
                a.audit_attempt,
                a.layer.as_str(),
                a.approved,
                a.open_blockers,
                a.diff_digest
            );
        }
    }

    out.push_str("\n## Layer B: Distilled Context\n");
    match &handoff.distiller_status {
        DistillerStatus::Succeeded => {
            out.push_str("- status: succeeded\n");
            if let Some(d) = &handoff.distilled {
                if let Some(next) = &d.recommended_next_action {
                    let _ = writeln!(out, "- recommended_next_action: {next}");
                }
                append_md_list(&mut out, "key_decisions", &d.key_decisions);
                append_md_list(&mut out, "dead_ends", &d.dead_ends);
                append_md_list(&mut out, "open_risks", &d.open_risks);
            }
        }
        DistillerStatus::Degraded { reason } => {
            let _ = writeln!(out, "- status: degraded ({reason})");
            out.push_str("- note: continuing with Deterministic Truth layer only.\n");
        }
        DistillerStatus::Skipped => {
            out.push_str("- status: skipped\n");
        }
    }

    out
}

fn append_md_list(out: &mut String, label: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "- {label}:");
    for item in items {
        let _ = writeln!(out, "  - {item}");
    }
}

/// Renders an orchestration plan deterministically from structured milestones.
pub fn render_plan_md(run_id: &str, objective: &str, milestones: &[MilestoneRecord]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Orchestration Plan — {run_id}");
    let _ = writeln!(out, "- objective: {}", scrub_prose(objective));
    let _ = writeln!(out, "- milestones: {}\n", milestones.len());
    for ms in milestones {
        let _ = writeln!(out, "## {}. {} (`{}`)", ms.seq_order, scrub_prose(&ms.title), ms.id);
        let _ = writeln!(out, "- status: {:?}", ms.status);
        let _ = writeln!(out, "- execution_mode: {:?}", ms.execution_mode);
        let _ = writeln!(out, "- scope: {}", ms.scope);
        if !ms.deps.is_empty() {
            let _ = writeln!(out, "- deps: {}", ms.deps.join(", "));
        }
        if !ms.write_allowlist.is_empty() {
            let _ = writeln!(out, "- write_allowlist: {}", ms.write_allowlist.join(", "));
        }
        if !ms.required_audit_layers.is_empty() {
            let layers = ms
                .required_audit_layers
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(out, "- required_audit_layers: {layers}");
        }
        if !ms.description.trim().is_empty() {
            let _ = writeln!(out, "- description: {}", scrub_prose(&ms.description));
        }
        if let Some(sha) = &ms.checkpoint_commit_sha {
            let _ = writeln!(out, "- checkpoint_commit_sha: {sha}");
        }
        out.push('\n');
    }
    out
}

/// Renders milestone audit verdicts deterministically into Markdown.
pub fn render_audit_md(milestone_id: &str, attempt: u32, verdicts: &[AuditVerdict]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Audit Report — {milestone_id} (attempt {attempt})\n");
    for v in verdicts {
        let _ = writeln!(out, "## {} (`{}`)", v.layer.as_str(), v.id);
        let _ = writeln!(out, "- approved: {}", v.approved);
        let _ = writeln!(out, "- superseded: {}", v.superseded);
        let _ = writeln!(
            out,
            "- audited_diff_digest: {}",
            v.snapshot.audited_diff_digest
        );
        if let Some(base) = &v.snapshot.audited_base_commit_sha {
            let _ = writeln!(out, "- audited_base_commit_sha: {base}");
        }
        let _ = writeln!(
            out,
            "- audit_config_version: {}",
            v.snapshot.audit_config_version
        );
        let _ = writeln!(out, "- summary: {}", scrub_prose(&v.summary));
        if !v.findings.is_empty() {
            out.push_str("- findings:\n");
            for f in &v.findings {
                let loc = match (f.file.as_deref(), f.line) {
                    (Some(file), Some(line)) => format!("{}:{line}", scrub_prose(file)),
                    (Some(file), None) => scrub_prose(file),
                    (None, _) => "general".to_owned(),
                };
                let _ = writeln!(out, "  - [{:?}] {loc}: {}", f.severity, scrub_prose(&f.rationale));
            }
        }
        out.push('\n');
    }
    out
}

fn validate_path_segment(label: &'static str, value: &str) -> MemResult<()> {
    let invalid = value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.contains('\0');
    if invalid {
        return Err(MemoryError::InvalidPathSegment {
            label,
            value: value.to_owned(),
        });
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("mirror path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Atomically writes `generations/gen-<NNNN>/handoff.{json,md}` under the external
/// orchestration mirror directory (`SwarmooPaths::orchestration_dir`).
pub fn write_generation_handoff_mirror(
    base_dir: &Path,
    handoff: &GenerationHandoff,
) -> MemResult<(PathBuf, PathBuf)> {
    let gen_dir = base_dir
        .join("generations")
        .join(format!("gen-{:04}", handoff.generation_to));
    let json_path = gen_dir.join("handoff.json");
    let md_path = gen_dir.join("handoff.md");
    let json_bytes = serde_json::to_vec_pretty(handoff)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let md_bytes = render_handoff_md(handoff).into_bytes();
    atomic_write(&json_path, &json_bytes)?;
    atomic_write(&md_path, &md_bytes)?;
    Ok((json_path, md_path))
}

/// Atomically writes `failovers/failover-<handoff_id>.md` outside `generations/gen-NNNN`.
pub fn write_failover_handoff_mirror(
    base_dir: &Path,
    handoff: &GenerationHandoff,
) -> MemResult<PathBuf> {
    validate_path_segment("handoff_id", &handoff.id)?;
    let path = base_dir
        .join("failovers")
        .join(format!("failover-{}.md", handoff.id));
    atomic_write(&path, render_handoff_md(handoff).as_bytes())?;
    Ok(path)
}

/// Atomically writes `plan.md` under the external orchestration mirror directory.
pub fn write_plan_mirror(
    base_dir: &Path,
    run_id: &str,
    objective: &str,
    milestones: &[MilestoneRecord],
) -> MemResult<PathBuf> {
    let path = base_dir.join("plan.md");
    atomic_write(&path, render_plan_md(run_id, objective, milestones).as_bytes())?;
    Ok(path)
}

/// Atomically writes `audits/ms-<milestone_id>-attempt-<attempt>.md`.
pub fn write_audit_mirror(
    base_dir: &Path,
    milestone_id: &str,
    attempt: u32,
    verdicts: &[AuditVerdict],
) -> MemResult<PathBuf> {
    validate_path_segment("milestone_id", milestone_id)?;
    let path = base_dir
        .join("audits")
        .join(format!("ms-{milestone_id}-attempt-{attempt}.md"));
    atomic_write(&path, render_audit_md(milestone_id, attempt, verdicts).as_bytes())?;
    Ok(path)
}
