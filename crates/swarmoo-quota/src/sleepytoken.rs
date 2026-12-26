use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use swarmoo_core::{EngineKind, QuotaSnapshot, SleepytokenConfig, redact_secrets};
use walkdir::WalkDir;

use crate::env::ProbeEnv;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdeaSource {
    SwarmooSession,
    MarkdownNote,
    RepoDoc,
    GhIssue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaCandidate {
    pub id: String,
    pub source: IdeaSource,
    pub origin: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SleepytokenContext<'a> {
    pub project_id: &'a str,
    pub repo_path: &'a Path,
    pub swarmoo_sessions_dir: Option<&'a Path>,
    pub enabled_engines: &'a [EngineKind],
    pub config: &'a SleepytokenConfig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SleepytokenDecision {
    pub engine: EngineKind,
    pub account_profile: Option<String>,
    pub window: String,
    pub remaining_pct: f32,
    pub time_to_reset_secs: u64,
    pub branch: String,
    pub candidate: IdeaCandidate,
}

/// Mandatory `ideas::redact` pipeline backed by `swarmoo_core::redact_secrets`.
pub fn redact_idea(text: &str) -> String {
    redact_secrets(text)
}

/// Formats a deterministic `sleepytoken/<date>-<idea>` branch name.
pub fn format_branch_name(date: NaiveDate, idea: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in idea.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "idea" } else { slug };
    format!("sleepytoken/{}-{slug}", date.format("%Y-%m-%d"))
}

/// Collects candidate ideas strictly from explicitly enabled sources and scrubs every
/// candidate through `redact_idea` before returning.
pub fn collect_candidates(env: &dyn ProbeEnv, ctx: &SleepytokenContext<'_>) -> Vec<IdeaCandidate> {
    if !ctx.config.enabled {
        return Vec::new();
    }
    let sources = &ctx.config.sources;
    let mut raw: Vec<(IdeaSource, String, String)> = Vec::new();

    if sources.swarmoo_sessions
        && let Some(dir) = ctx.swarmoo_sessions_dir
    {
        for path in sorted_files(dir, &["md", "txt", "jsonl"]) {
            if let Ok(content) = fs::read_to_string(&path) {
                let origin = path.display().to_string();
                for line in extract_idea_lines(&content, false) {
                    raw.push((IdeaSource::SwarmooSession, origin.clone(), line));
                }
            }
        }
    }

    for dir in &sources.markdown_dirs {
        for path in sorted_files(dir, &["md"]) {
            if let Ok(content) = fs::read_to_string(&path) {
                let origin = path.display().to_string();
                for line in extract_idea_lines(&content, true) {
                    raw.push((IdeaSource::MarkdownNote, origin.clone(), line));
                }
            }
        }
    }

    if sources.repo_docs {
        for path in repo_idea_docs(ctx.repo_path) {
            if let Ok(content) = fs::read_to_string(&path) {
                let origin = path
                    .strip_prefix(ctx.repo_path)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                for line in extract_idea_lines(&content, true) {
                    raw.push((IdeaSource::RepoDoc, origin.clone(), line));
                }
            }
        }
    }

    if sources.gh_issues {
        raw.extend(collect_gh_issues(env));
    }

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (source, origin, text) in raw {
        let scrubbed = redact_idea(&text).trim().to_string();
        if scrubbed.is_empty() {
            continue;
        }
        let dedup = scrubbed.to_ascii_lowercase();
        if !seen.insert(dedup) {
            continue;
        }
        let id = format!("{}-{:03}", ctx.project_id, out.len() + 1);
        out.push(IdeaCandidate {
            id,
            source,
            origin,
            text: scrubbed,
        });
    }
    out
}

/// Evaluates whether idle quota satisfies `time_to_reset <= max_reset_window_secs` AND
/// `remaining_pct >= min_remaining_pct` for an opted-in (and Tier-1 by default) engine.
pub fn evaluate_trigger(
    config: &SleepytokenConfig,
    snapshot: &QuotaSnapshot,
    now: DateTime<Utc>,
    allowed_engines: &[EngineKind],
    candidates: &[IdeaCandidate],
) -> Option<SleepytokenDecision> {
    if !config.enabled || candidates.is_empty() || allowed_engines.is_empty() {
        return None;
    }
    let now_ts = now.timestamp();
    let max_secs = config.max_reset_window_secs as i64;

    let best = snapshot
        .windows
        .iter()
        .filter(|w| !w.rate_limited)
        .filter(|w| !snapshot.blocked_engines.contains(&w.engine))
        .filter(|w| allowed_engines.contains(&w.engine))
        .filter(|w| !config.tier1_only || w.engine.is_tier1())
        .filter(|w| w.remaining_pct >= config.min_remaining_pct)
        .filter_map(|w| {
            let reset_ts = w.resets_at_epoch_secs?;
            let delta = reset_ts - now_ts;
            (delta > 0 && delta <= max_secs).then_some((w, delta as u64))
        })
        .min_by(|(wa, da), (wb, db)| {
            da.cmp(db)
                .then_with(|| wb.remaining_pct.total_cmp(&wa.remaining_pct))
        })?;

    let (win, time_to_reset_secs) = best;
    let candidate = candidates[0].clone();
    let branch = format_branch_name(now.date_naive(), &candidate.text);
    Some(SleepytokenDecision {
        engine: win.engine,
        account_profile: win.account_profile.clone(),
        window: win.window.clone(),
        remaining_pct: win.remaining_pct,
        time_to_reset_secs,
        branch,
        candidate,
    })
}

fn sorted_files(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| exts.iter().any(|x| x.eq_ignore_ascii_case(ext)))
        })
        .map(|e| e.into_path())
        .collect();
    files.sort();
    files
}

fn repo_idea_docs(repo_path: &Path) -> Vec<PathBuf> {
    let mut docs = Vec::new();
    for dir in [repo_path.to_path_buf(), repo_path.join("docs")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "todo.md" | "roadmap.md" | "ideas.md"
            ) {
                docs.push(path);
            }
        }
    }
    docs.sort();
    docs
}

fn extract_idea_lines(content: &str, include_checkboxes: bool) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if include_checkboxes
            && let Some(rest) = line
                .strip_prefix("- [ ] ")
                .or_else(|| line.strip_prefix("* [ ] "))
        {
            let cleaned = rest.trim();
            if !cleaned.is_empty() {
                out.push(cleaned.to_string());
                continue;
            }
        }
        let stripped = line
            .trim_start_matches(['-', '*', '+', '/'])
            .trim_start_matches('#')
            .trim();
        let upper = stripped.to_ascii_uppercase();
        if upper.starts_with("TODO:")
            || upper.starts_with("FIXME:")
            || upper.starts_with("IDEA:")
            || upper.starts_with("NEXT:")
        {
            out.push(stripped.to_string());
        }
    }
    out
}

#[derive(Deserialize)]
struct GhIssue {
    number: u64,
    title: String,
    #[serde(default)]
    body: String,
}

fn collect_gh_issues(env: &dyn ProbeEnv) -> Vec<(IdeaSource, String, String)> {
    let Ok((0, stdout)) = env.run_probe_cmd(
        "gh",
        &[
            "issue",
            "list",
            "--json",
            "number,title,body",
            "--state",
            "open",
        ],
        &[],
    ) else {
        return Vec::new();
    };
    let Ok(issues) = serde_json::from_slice::<Vec<GhIssue>>(&stdout) else {
        return Vec::new();
    };
    issues
        .into_iter()
        .map(|issue| {
            let text = if issue.body.trim().is_empty() {
                issue.title
            } else {
                format!("{}: {}", issue.title, issue.body.trim())
            };
            (IdeaSource::GhIssue, format!("gh#{}", issue.number), text)
        })
        .collect()
}
