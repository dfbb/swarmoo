mod rotation;

use std::path::Path;

use swarmoo_core::{MemoryTier, SearchHit};
use swarmoo_store::{StoreError, SwarmooStore, project_namespace};
use thiserror::Error;
use walkdir::{DirEntry, WalkDir};

pub use crate::rotation::{
    DEFAULT_ROTATION_THRESHOLD, HandoffInput, RotationDecision, RotationReason, SubSessionSummary,
    build_handoff_md, evaluate_rotation, format_sub_session_summary,
};

pub const HOT_TOKEN_BUDGET: usize = 1_500;
const MAX_SCAN_RECORDS: usize = 500;
const MAX_REPO_FILE_BYTES: u64 = 512 * 1024;

pub type Result<T> = std::result::Result<T, MemoryError>;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HotContextInput {
    pub project_constraints: Vec<String>,
    pub blackboard_pointers: Vec<String>,
    pub role_card: String,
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

/// Reads Project constraints and active Blackboard key pointers (never raw chat)
/// from `store` and compiles them strictly within `HOT_TOKEN_BUDGET`.
pub fn compile_hot_context_from_store(
    store: &SwarmooStore,
    project_id: &str,
    role_card: &str,
) -> Result<String> {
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

    Ok(compile_hot_context(
        &HotContextInput {
            project_constraints,
            blackboard_pointers,
            role_card: role_card.to_owned(),
        },
        HOT_TOKEN_BUDGET,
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
        for entry in store.list_blackboard(&ns, None)? {
            let combined = format!("{} {}", entry.key, entry.value_json);
            if matches_all_terms(&combined, &terms) {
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
        for msg in store.list_project_chat_messages(project_id, MAX_SCAN_RECORDS)? {
            if matches_all_terms(&msg.content, &terms) {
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
    }

    if hits.len() < limit {
        for entry in store.list_cost_entries(Some(project_id), MAX_SCAN_RECORDS)? {
            let combined = format!("{} {} {}", entry.bot_id, entry.reason, entry.est_usage_json);
            if matches_all_terms(&combined, &terms) {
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
    }

    Ok(hits)
}
