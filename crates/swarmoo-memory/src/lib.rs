mod handoff;
mod rotation;

use std::fmt::Write as _;
use std::path::Path;

use swarmoo_core::{
    DEFAULT_HOT_TOKEN_BUDGET, DEFAULT_ORCHESTRATION_HOT_MEMORY_BUDGET, DistillerStatus,
    GenerationHandoff, MemoryTier, ResolvedCapabilityBundle, SearchHit,
};
use swarmoo_store::{StoreError, SwarmooStore, project_namespace};
use thiserror::Error;
use walkdir::{DirEntry, WalkDir};

pub use crate::handoff::{
    DEFAULT_HARD_CONSTRAINT, HANDOFF_FORMAT_VERSION, HandoffBuildInput, HandoffBuilder,
    HandoffValidationError, LiveDbHandoffState, compute_truth_sha256, render_audit_md,
    render_handoff_md, render_plan_md, sha256_hex, validate_handoff_for_resume,
    write_audit_mirror, write_failover_handoff_mirror, write_generation_handoff_mirror,
    write_plan_mirror,
};
pub use crate::rotation::{
    DEFAULT_ROTATION_THRESHOLD, GenerationRotationDecision, GenerationRotationInput,
    GenerationRotationPolicy, GenerationRotationTrigger, HandoffInput, RotationDecision,
    RotationEvaluator, RotationReason, SubSessionSummary, build_handoff_md, evaluate_rotation,
    format_sub_session_summary,
};

pub const HOT_TOKEN_BUDGET: usize = DEFAULT_HOT_TOKEN_BUDGET;
pub const ORCHESTRATION_HOT_TOKEN_BUDGET: usize = DEFAULT_ORCHESTRATION_HOT_MEMORY_BUDGET;
pub const ON_DEMAND_RESERVE_TOKENS: usize = 250;
pub const BLACKBOARD_MIN_RESERVE_TOKENS: usize = 100;
const ROLE_PROMPT_MIN_RESERVE_TOKENS: usize = 48;
const MAX_ON_DEMAND_DESC_CHARS: usize = 120;
const MAX_REPO_FILE_BYTES: u64 = 512 * 1024;

pub type Result<T> = std::result::Result<T, MemoryError>;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("handoff validation error: {0}")]
    Handoff(#[from] HandoffValidationError),
    #[error("invalid path segment for `{label}`: `{value}`")]
    InvalidPathSegment { label: &'static str, value: String },
    #[error(
        "mandatory goal and hard constraints require {required_tokens} tokens, exceeding available Priority-0 Hot Memory budget {available_tokens}"
    )]
    ConstraintsExceedHotBudget {
        required_tokens: usize,
        available_tokens: usize,
    },
}

impl MemoryError {
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::Handoff(err) => Some(err.code()),
            Self::InvalidPathSegment { .. } => Some("path_traversal"),
            Self::ConstraintsExceedHotBudget { .. } => Some("constraints_exceed_hot_budget"),
            Self::Store(_) | Self::Io(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HotContextInput {
    pub project_constraints: Vec<String>,
    pub blackboard_pointers: Vec<String>,
    pub role_card: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleHotMemoryInput<'a> {
    pub bundle: &'a ResolvedCapabilityBundle,
    pub assignment_lines: Vec<String>,
    pub project_constraints: Vec<String>,
    pub blackboard_pointers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffHotMemoryInput<'a> {
    pub bundle_input: &'a BundleHotMemoryInput<'a>,
    pub handoff: &'a GenerationHandoff,
    pub active_milestone_id: Option<&'a str>,
}

/// Deterministic conservative token estimator (1 token per non-ASCII char,
/// ceil(ascii_chars / 4) for ASCII) so CJK never overflows budgets.
pub fn estimate_tokens(text: &str) -> usize {
    let mut non_ascii = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    non_ascii + ascii.div_ceil(4)
}

pub fn truncate_to_tokens(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() {
        return String::new();
    }
    if estimate_tokens(text) <= max_tokens {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut non_ascii = 0usize;
    let mut ascii = 0usize;
    for ch in text.chars() {
        let next_non_ascii = non_ascii + usize::from(!ch.is_ascii());
        let next_ascii = ascii + usize::from(ch.is_ascii());
        if next_non_ascii + next_ascii.div_ceil(4) > max_tokens {
            break;
        }
        non_ascii = next_non_ascii;
        ascii = next_ascii;
        out.push(ch);
    }
    out
}

fn clamp_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 3 {
        let trimmed: String = head.chars().take(max_chars - 3).collect();
        format!("{trimmed}...")
    } else {
        head
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_on_demand_lines(bundle: &ResolvedCapabilityBundle) -> Vec<String> {
    bundle
        .on_demand_skills
        .iter()
        .map(|s| {
            let desc = clamp_chars(&one_line(&s.description), MAX_ON_DEMAND_DESC_CHARS);
            format!(
                "- {}@v{}: {} -> pull via skill_read(skill_id=\"{}\")",
                s.id, s.version, desc, s.id
            )
        })
        .collect()
}

fn protected_reserves(
    on_demand_lines: &[String],
    bb_items: &[String],
    max_tokens: usize,
) -> (usize, usize) {
    let on_demand_header = "## Available On-Demand Skills (Progressive Disclosure)";
    let on_demand_reserve = if on_demand_lines.is_empty() {
        0
    } else {
        let preview = format!("\n\n{on_demand_header}\n{}", on_demand_lines.join("\n"));
        estimate_tokens(&preview).min(ON_DEMAND_RESERVE_TOKENS)
    };
    let bb_reserve = if bb_items.is_empty() {
        0
    } else {
        BLACKBOARD_MIN_RESERVE_TOKENS.min(max_tokens)
    };
    (on_demand_reserve, bb_reserve)
}

/// Compiles Priority-0 Generation Handoff projection strictly above Role Prompt & Skills
/// while preserving protected `on_demand` Skill (`250` tokens), Blackboard (`100` tokens),
/// and Role Prompt floors. Returns `ConstraintsExceedHotBudget` rather than truncating
/// mandatory constraints or falling back to a handoff-less prompt.
pub fn compile_hot_memory_with_handoff(
    input: &HandoffHotMemoryInput<'_>,
    max_tokens: usize,
) -> Result<String> {
    let bundle_input = input.bundle_input;
    let handoff = input.handoff;
    let t = &handoff.truth;

    let mut mandatory = String::from("## Generation Handoff (Priority 0)");
    let _ = write!(
        mandatory,
        "\n- handoff_id: {} (gen {}->{}; call orchestration_handoff_get(run_id=\"{}\", generation={}))",
        handoff.id, handoff.generation_from, handoff.generation_to, handoff.run_id, handoff.generation_to
    );
    let total_ms = t
        .completed_milestone_ids
        .len()
        .saturating_add(t.remaining_milestone_ids.len());
    let total_tasks = t
        .completed_task_ids
        .len()
        .saturating_add(t.remaining_task_ids.len());
    let active_ms = input
        .active_milestone_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let _ = write!(
        mandatory,
        "\n- milestone: {active_ms} (milestones {}/{total_ms}, tasks {}/{total_tasks})",
        t.completed_milestone_ids.len(),
        t.completed_task_ids.len()
    );
    if let Some(sha) = t.head_commit_sha.as_deref().filter(|s| !s.is_empty()) {
        let _ = write!(mandatory, "\n- head_commit_sha: {sha}");
    }
    let _ = write!(mandatory, "\n- goal: {}", t.immutable_goal.trim());
    for constraint in &t.hard_constraints {
        let _ = write!(mandatory, "\n- constraint: {}", constraint.trim());
    }

    let on_demand_lines = format_on_demand_lines(bundle_input.bundle);
    let bb_items: Vec<String> = bundle_input
        .blackboard_pointers
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let (on_demand_reserve, bb_reserve) = protected_reserves(&on_demand_lines, &bb_items, max_tokens);
    let role_reserve = if bundle_input.bundle.prompt_body.trim().is_empty() {
        0
    } else {
        ROLE_PROMPT_MIN_RESERVE_TOKENS
    };
    let sep_tokens = estimate_tokens("\n\n");
    let reserved_downstream = role_reserve
        .saturating_add(on_demand_reserve)
        .saturating_add(bb_reserve)
        .saturating_add(sep_tokens);
    let available_for_p0 = max_tokens.saturating_sub(reserved_downstream);
    let required_tokens = estimate_tokens(&mandatory);
    if required_tokens > available_for_p0 {
        return Err(MemoryError::ConstraintsExceedHotBudget {
            required_tokens,
            available_tokens: available_for_p0,
        });
    }

    let p0_cap = (max_tokens * 45 / 100)
        .max(required_tokens)
        .min(available_for_p0);
    let mut p0_out = mandatory;

    match &handoff.distiller_status {
        DistillerStatus::Succeeded => {
            if let Some(d) = &handoff.distilled {
                let mut distilled_lines = Vec::new();
                if let Some(next) = d.recommended_next_action.as_deref().filter(|s| !s.is_empty()) {
                    distilled_lines.push(format!("- next_action: {next}"));
                }
                for item in &d.key_decisions {
                    distilled_lines.push(format!("- decision: {item}"));
                }
                for item in &d.dead_ends {
                    distilled_lines.push(format!("- dead_end: {item}"));
                }
                for item in &d.open_risks {
                    distilled_lines.push(format!("- risk: {item}"));
                }
                append_lines_within(&mut p0_out, &distilled_lines, p0_cap);
            }
        }
        DistillerStatus::Degraded { reason } => {
            let line = format!("\n- distiller: degraded ({reason})");
            if estimate_tokens(&p0_out) + estimate_tokens(&line) <= p0_cap {
                p0_out.push_str(&line);
            }
        }
        DistillerStatus::Skipped => {}
    }

    let mut overflowed = false;
    overflowed |= append_id_preview(
        &mut p0_out,
        "completed_milestones",
        t.completed_milestone_ids.iter().map(String::as_str),
        p0_cap,
    );
    overflowed |= append_id_preview(
        &mut p0_out,
        "remaining_milestones",
        t.remaining_milestone_ids.iter().map(String::as_str),
        p0_cap,
    );
    if !t.ratchet_ledger.is_empty() {
        let line = format!("\n- ratchet_ledger: {} entries", t.ratchet_ledger.len());
        if estimate_tokens(&p0_out) + estimate_tokens(&line) <= p0_cap {
            p0_out.push_str(&line);
        } else {
            overflowed = true;
        }
    }
    if !t.audit_ledger.is_empty() {
        let line = format!("\n- audit_ledger: {} entries", t.audit_ledger.len());
        if estimate_tokens(&p0_out) + estimate_tokens(&line) <= p0_cap {
            p0_out.push_str(&line);
        } else {
            overflowed = true;
        }
    }
    if overflowed {
        let pointer = format!(
            "\n- more_details: call orchestration_handoff_get(run_id=\"{}\", generation={})",
            handoff.run_id, handoff.generation_to
        );
        if estimate_tokens(&p0_out) + estimate_tokens(&pointer) <= p0_cap {
            p0_out.push_str(&pointer);
        }
    }

    let rest_budget = max_tokens.saturating_sub(estimate_tokens(&p0_out) + sep_tokens);
    let rest = compile_hot_memory(bundle_input, rest_budget);
    if rest.is_empty() {
        Ok(p0_out)
    } else {
        Ok(format!("{p0_out}\n\n{rest}"))
    }
}

fn append_lines_within(out: &mut String, lines: &[String], budget: usize) {
    for line in lines {
        let entry = format!("\n{line}");
        if estimate_tokens(out) + estimate_tokens(&entry) > budget {
            break;
        }
        out.push_str(&entry);
    }
}

fn append_id_preview<'a>(
    out: &mut String,
    label: &str,
    ids: impl Iterator<Item = &'a str>,
    budget: usize,
) -> bool {
    let all: Vec<&str> = ids.collect();
    if all.is_empty() {
        return false;
    }
    const MAX_PREVIEW_IDS: usize = 8;
    let shown = &all[..all.len().min(MAX_PREVIEW_IDS)];
    let omitted = all.len().saturating_sub(shown.len());
    let suffix = if omitted > 0 {
        format!(", ... (+{omitted} more)")
    } else {
        String::new()
    };
    let line = format!("\n- {label}: {}{suffix}", shown.join(", "));
    if estimate_tokens(out) + estimate_tokens(&line) <= budget {
        out.push_str(&line);
        omitted > 0
    } else {
        true
    }
}

/// 5-priority token-budgeted Hot Memory compiler consuming a stripped `ResolvedCapabilityBundle`.
/// Reserves a protected floor for the `on_demand` 1-line Skill index so large `Always` skills
/// truncate cleanly without starving progressive-disclosure discovery.
pub fn compile_hot_memory(input: &BundleHotMemoryInput<'_>, max_tokens: usize) -> String {
    if max_tokens == 0 {
        return String::new();
    }

    let mut out = String::new();

    // 1. Active stripped Role Prompt (up to 45% of total budget).
    let prompt_body = input.bundle.prompt_body.trim();
    if !prompt_body.is_empty() {
        let prompt_cap = (max_tokens * 45) / 100;
        let header = "## Role Prompt\n";
        let header_tokens = estimate_tokens(header);
        if prompt_cap > header_tokens {
            out.push_str(header);
            let body_cap = prompt_cap - header_tokens;
            out.push_str(&truncate_to_tokens(prompt_body, body_cap));
        }
    }

    // 2. Assignment & Project Constraints (up to 20% of total budget).
    let constraint_items: Vec<String> = input
        .assignment_lines
        .iter()
        .chain(&input.project_constraints)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if !constraint_items.is_empty() {
        let constraints_cap = (max_tokens * 20) / 100;
        let section_budget = estimate_tokens(&out)
            .saturating_add(constraints_cap)
            .min(max_tokens);
        append_section(
            &mut out,
            "## Assignment & Project Constraints",
            &constraint_items,
            section_budget,
        );
    }

    // Pre-compute reserved floor for Priority 4 (on_demand index) and Priority 5 (Blackboard).
    let on_demand_lines = format_on_demand_lines(input.bundle);
    let on_demand_header = "## Available On-Demand Skills (Progressive Disclosure)";
    let bb_items: Vec<String> = input
        .blackboard_pointers
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let (on_demand_reserve, bb_reserve) = protected_reserves(&on_demand_lines, &bb_items, max_tokens);

    // 3. Always Skill bodies (capped so on_demand index and Blackboard keep their reserved floor).
    let always_ceiling = max_tokens
        .saturating_sub(on_demand_reserve)
        .saturating_sub(bb_reserve);
    if !input.bundle.always_skills.is_empty() {
        let prefix = if out.is_empty() { "" } else { "\n\n" };
        let section_header = format!("{prefix}## Active Skills (Always)");
        if estimate_tokens(&out) + estimate_tokens(&section_header) < always_ceiling {
            out.push_str(&section_header);
            for skill in &input.bundle.always_skills {
                let body = skill.stripped_body.trim();
                let skill_header = format!("\n\n### Skill: {}@v{}\n", skill.id, skill.version);
                let used = estimate_tokens(&out);
                if used >= always_ceiling {
                    break;
                }
                let rem = always_ceiling - used;
                let header_tokens = estimate_tokens(&skill_header);
                if header_tokens >= rem {
                    break;
                }
                out.push_str(&skill_header);
                let body_rem = rem - header_tokens;
                if estimate_tokens(body) <= body_rem {
                    out.push_str(body);
                } else {
                    let marker = format!(
                        "\n...[truncated to fit Hot Memory; call skill_read(skill_id=\"{}\") for full instructions]",
                        skill.id
                    );
                    let marker_tokens = estimate_tokens(&marker);
                    if body_rem > marker_tokens {
                        out.push_str(&truncate_to_tokens(body, body_rem - marker_tokens));
                        out.push_str(&marker);
                    } else {
                        out.push_str(&truncate_to_tokens(&marker, body_rem));
                    }
                    break;
                }
            }
        }
    }

    // 4. On-Demand 1-line Skill index (protected by on_demand_reserve).
    if !on_demand_lines.is_empty() {
        let on_demand_ceiling = max_tokens.saturating_sub(bb_reserve);
        let prefix = if out.is_empty() { "" } else { "\n\n" };
        let header = format!("{prefix}{on_demand_header}");
        if estimate_tokens(&out) + estimate_tokens(&header) < on_demand_ceiling {
            out.push_str(&header);
            for line in &on_demand_lines {
                let entry = format!("\n{line}");
                if estimate_tokens(&out) + estimate_tokens(&entry) > on_demand_ceiling {
                    break;
                }
                out.push_str(&entry);
            }
        }
    }

    // 5. Active Blackboard Pointers filling remaining budget up to max_tokens.
    append_section(&mut out, "## Active Blackboard Pointers", &bb_items, max_tokens);

    truncate_to_tokens(&out, max_tokens)
}

/// Deterministically compiles Project hard constraints, active Blackboard key
/// pointers, and role card strictly within `min(max_tokens, HOT_TOKEN_BUDGET)`.
pub fn compile_hot_context(input: &HotContextInput, max_tokens: usize) -> String {
    let budget = max_tokens.min(HOT_TOKEN_BUDGET);
    let mut out = String::new();

    append_section(&mut out, "## Project Constraints", &input.project_constraints, budget);
    append_section(
        &mut out,
        "## Active Blackboard Pointers",
        &input.blackboard_pointers,
        budget,
    );

    let role = input.role_card.trim();
    if !role.is_empty() {
        let prefix = if out.is_empty() { "" } else { "\n\n" };
        let header = format!("{prefix}## Role Card\n");
        let used = estimate_tokens(&out);
        let header_tokens = estimate_tokens(&header);
        if used + header_tokens < budget {
            out.push_str(&header);
            let remaining = budget - estimate_tokens(&out);
            out.push_str(&truncate_to_tokens(role, remaining));
        }
    }

    truncate_to_tokens(&out, budget)
}

fn append_section(out: &mut String, title: &str, items: &[String], budget: usize) {
    let non_empty: Vec<&str> = items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        return;
    }
    let prefix = if out.is_empty() { "" } else { "\n\n" };
    let header = format!("{prefix}{title}");
    if estimate_tokens(out) + estimate_tokens(&header) >= budget {
        return;
    }
    out.push_str(&header);
    for item in non_empty {
        let line = format!("\n- {item}");
        if estimate_tokens(out) + estimate_tokens(&line) > budget {
            break;
        }
        out.push_str(&line);
    }
}

fn load_store_hot_inputs(
    store: &SwarmooStore,
    project_id: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let project_constraints = store
        .get_project(project_id)?
        .and_then(|p| {
            p.config_json.get("constraints").and_then(|v| {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
            })
        })
        .unwrap_or_default();

    let ns = project_namespace(project_id);
    let blackboard_pointers = store
        .list_blackboard(&ns, None)?
        .into_iter()
        .map(|entry| format!("{ns}/{}@v{}", entry.key, entry.version))
        .collect();

    Ok((project_constraints, blackboard_pointers))
}

/// Reads Project constraints and active Blackboard key pointers (never raw chat)
/// from `store` and compiles them strictly within `HOT_TOKEN_BUDGET`.
pub fn compile_hot_context_from_store(
    store: &SwarmooStore,
    project_id: &str,
    role_card: &str,
) -> Result<String> {
    let (project_constraints, blackboard_pointers) = load_store_hot_inputs(store, project_id)?;
    Ok(compile_hot_context(
        &HotContextInput {
            project_constraints,
            blackboard_pointers,
            role_card: role_card.to_owned(),
        },
        HOT_TOKEN_BUDGET,
    ))
}

/// Compiles a 5-priority Hot Memory snapshot from `store` and a resolved capability bundle.
pub fn compile_hot_memory_from_store(
    store: &SwarmooStore,
    project_id: &str,
    bundle: &ResolvedCapabilityBundle,
    assignment_lines: Vec<String>,
    max_tokens: usize,
) -> Result<String> {
    let (project_constraints, blackboard_pointers) = load_store_hot_inputs(store, project_id)?;
    Ok(compile_hot_memory(
        &BundleHotMemoryInput {
            bundle,
            assignment_lines,
            project_constraints,
            blackboard_pointers,
        },
        max_tokens,
    ))
}

fn query_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

fn matches_all_terms(haystack: &str, terms: &[String]) -> bool {
    let lower = haystack.to_ascii_lowercase();
    terms.iter().all(|term| lower.contains(term))
}

fn make_snippet(content: &str, terms: &[String], max_chars: usize) -> String {
    let line = content
        .lines()
        .find(|l| {
            let lower = l.to_ascii_lowercase();
            terms.iter().any(|t| lower.contains(t))
        })
        .unwrap_or_else(|| content.lines().next().unwrap_or(content));
    clamp_chars(line.trim(), max_chars)
}

fn is_ignored_dir(entry: &DirEntry) -> bool {
    entry.file_type().is_dir()
        && entry
            .file_name()
            .to_str()
            .is_some_and(|n| matches!(n, ".git" | "target" | "node_modules" | "3rd"))
}

fn is_repo_truth_doc(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    if !(lower.ends_with(".md") || lower.ends_with(".txt")) {
        return false;
    }
    if lower.contains("spec") || lower.contains("adr") || lower.contains("notes") {
        return true;
    }
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "adr" | "notes" | "specs"))
    })
}

/// On-demand Warm tier retrieval across FTS5 `memory_entries`, CAS Blackboard,
/// and in-repo `SPEC`/`ADR`/`NOTES` docs.
pub fn search_warm(
    store: &SwarmooStore,
    project_id: &str,
    repo_root: &Path,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let terms = query_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }

    let mut hits = store.search_memory_fts(project_id, query, Some(MemoryTier::Warm), limit)?;

    if hits.len() < limit {
        let ns = project_namespace(project_id);
        let remaining = limit - hits.len();
        for entry in store.search_blackboard_terms(&ns, &terms, remaining)? {
            hits.push(SearchHit {
                id: format!("{ns}#{}", entry.key),
                tier: MemoryTier::Warm,
                ref_key: format!("{ns}/{}@v{}", entry.key, entry.version),
                snippet: make_snippet(&entry.value_json, &terms, 200),
                score: 0.5,
            });
            if hits.len() >= limit {
                return Ok(hits);
            }
        }
    }

    if hits.len() < limit && repo_root.exists() {
        let walker = WalkDir::new(repo_root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_ignored_dir(e));
        for entry in walker.flatten() {
            if !entry.file_type().is_file() || !is_repo_truth_doc(entry.path()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > MAX_REPO_FILE_BYTES {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            if !matches_all_terms(&text, &terms) {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(repo_root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            hits.push(SearchHit {
                id: format!("repo:{rel}"),
                tier: MemoryTier::Warm,
                ref_key: rel,
                snippet: make_snippet(&text, &terms, 200),
                score: 0.7,
            });
            if hits.len() >= limit {
                break;
            }
        }
    }

    Ok(hits)
}

/// Explicit-only Cold tier recall returning bounded snippets from archived
/// transcripts (`memory_fts`), `chat_messages`, and `cost_ledger` audit rows.
pub fn search_cold(
    store: &SwarmooStore,
    project_id: &str,
    query: &str,
    limit: usize,
    max_snippet_chars: usize,
) -> Result<Vec<SearchHit>> {
    if limit == 0 || max_snippet_chars == 0 {
        return Ok(Vec::new());
    }
    let terms = query_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }

    let mut hits: Vec<SearchHit> = store
        .search_memory_fts(project_id, query, Some(MemoryTier::Cold), limit)?
        .into_iter()
        .map(|mut h| {
            h.snippet = clamp_chars(&h.snippet, max_snippet_chars);
            h
        })
        .collect();

    if hits.len() < limit {
        let remaining = limit - hits.len();
        for msg in store.search_project_chat_terms(project_id, &terms, remaining)? {
            hits.push(SearchHit {
                id: format!("chat:{}", msg.id),
                tier: MemoryTier::Cold,
                ref_key: format!("chat/{}/{}", msg.channel_id, msg.id),
                snippet: make_snippet(&msg.content, &terms, max_snippet_chars),
                score: 0.8,
            });
            if hits.len() >= limit {
                return Ok(hits);
            }
        }
    }

    if hits.len() < limit {
        let remaining = limit - hits.len();
        for entry in store.search_cost_terms(project_id, &terms, remaining)? {
            hits.push(SearchHit {
                id: format!("audit:{}", entry.id),
                tier: MemoryTier::Cold,
                ref_key: format!("audit/{}/{}", entry.bot_id, entry.id),
                snippet: make_snippet(&entry.reason, &terms, max_snippet_chars),
                score: 0.9,
            });
            if hits.len() >= limit {
                break;
            }
        }
    }

    Ok(hits)
}
