use std::fs;
use std::path::Path;

use regex_lite::Regex;
use swarmoo_core::{CompletionCriterion, RatchetResult};
use swarmoo_store::{SwarmooStore, project_namespace};
use swarmoo_worktree::{resolve_contained_path, run_git};

use crate::orchestrator::anti_tamper::CriterionResult;

pub const CRITERION_RATCHET_ID: &str = "__completion_criterion__";

/// Context passed to `evaluate_criteria` for deterministic Layer 1 verification.
pub struct CriterionEvalCtx<'a> {
    pub worktree_path: &'a Path,
    pub audit_base_commit_sha: Option<&'a str>,
    pub ratchet_results: &'a [RatchetResult],
    pub store: Option<&'a SwarmooStore>,
    pub project_id: Option<&'a str>,
}

/// Evaluates every `CompletionCriterion` deterministically inside the active Worktree,
/// enforcing canonical symlink containment on all file-backed criteria.
pub fn evaluate_criteria(
    criteria: &[CompletionCriterion],
    ctx: &CriterionEvalCtx<'_>,
) -> Vec<CriterionResult> {
    criteria
        .iter()
        .enumerate()
        .map(|(index, criterion)| evaluate_one(index, criterion, ctx))
        .collect()
}

fn evaluate_one(
    index: usize,
    criterion: &CompletionCriterion,
    ctx: &CriterionEvalCtx<'_>,
) -> CriterionResult {
    match criterion {
        CompletionCriterion::RatchetPass { ratchet_id } => {
            let matched = ctx
                .ratchet_results
                .iter()
                .find(|r| r.ratchet_id == *ratchet_id);
            let (passed, detail) = match matched {
                Some(r) if r.verified_by_daemon && r.exit_code == 0 && !r.timed_out => {
                    (true, format!("ratchet '{ratchet_id}' passed"))
                }
                Some(r) => (
                    false,
                    format!(
                        "ratchet '{ratchet_id}' failed (verified={}, exit_code={}, timed_out={})",
                        r.verified_by_daemon, r.exit_code, r.timed_out
                    ),
                ),
                None => (
                    false,
                    format!("ratchet '{ratchet_id}' was not executed by daemon"),
                ),
            };
            CriterionResult {
                index,
                kind: "ratchet_pass".into(),
                passed,
                detail,
                symlink_escape: false,
            }
        }
        CompletionCriterion::FileExists { path } => match resolve_contained_path(ctx.worktree_path, path) {
            Ok(resolved) => {
                let exists = resolved.exists();
                CriterionResult {
                    index,
                    kind: "file_exists".into(),
                    passed: exists,
                    detail: if exists {
                        format!("file exists: {path}")
                    } else {
                        format!("file missing: {path}")
                    },
                    symlink_escape: false,
                }
            }
            Err(err) => CriterionResult {
                index,
                kind: "file_exists".into(),
                passed: false,
                detail: format!("path containment rejected '{path}': {err}"),
                symlink_escape: true,
            },
        },
        CompletionCriterion::FileMatchesRegex {
            path,
            pattern,
            must_match,
        } => {
            let resolved = match resolve_contained_path(ctx.worktree_path, path) {
                Ok(p) => p,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "file_matches_regex".into(),
                        passed: false,
                        detail: format!("path containment rejected '{path}': {err}"),
                        symlink_escape: true,
                    };
                }
            };
            let re = match Regex::new(pattern) {
                Ok(r) => r,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "file_matches_regex".into(),
                        passed: false,
                        detail: format!("invalid regex '{pattern}': {err}"),
                        symlink_escape: false,
                    };
                }
            };
            let content = match fs::read_to_string(&resolved) {
                Ok(c) => c,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "file_matches_regex".into(),
                        passed: false,
                        detail: format!("failed to read '{path}': {err}"),
                        symlink_escape: false,
                    };
                }
            };
            let matched = re.is_match(&content);
            let passed = matched == *must_match;
            CriterionResult {
                index,
                kind: "file_matches_regex".into(),
                passed,
                detail: format!(
                    "regex '{pattern}' on '{path}': matched={matched}, expected={must_match}"
                ),
                symlink_escape: false,
            }
        }
        CompletionCriterion::JsonPathEquals {
            path,
            pointer,
            expected,
        } => {
            let resolved = match resolve_contained_path(ctx.worktree_path, path) {
                Ok(p) => p,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "json_path_equals".into(),
                        passed: false,
                        detail: format!("path containment rejected '{path}': {err}"),
                        symlink_escape: true,
                    };
                }
            };
            let content = match fs::read_to_string(&resolved) {
                Ok(c) => c,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "json_path_equals".into(),
                        passed: false,
                        detail: format!("failed to read JSON '{path}': {err}"),
                        symlink_escape: false,
                    };
                }
            };
            let parsed: serde_json::Value = match serde_json::from_str(&content) {
                Ok(v) => v,
                Err(err) => {
                    return CriterionResult {
                        index,
                        kind: "json_path_equals".into(),
                        passed: false,
                        detail: format!("invalid JSON in '{path}': {err}"),
                        symlink_escape: false,
                    };
                }
            };
            let actual = parsed.pointer(pointer);
            let passed = actual == Some(expected);
            CriterionResult {
                index,
                kind: "json_path_equals".into(),
                passed,
                detail: if passed {
                    format!("'{path}' pointer '{pointer}' matched expected value")
                } else {
                    format!(
                        "'{path}' pointer '{pointer}' mismatch: got {actual:?}, expected {expected:?}"
                    )
                },
                symlink_escape: false,
            }
        }
        CompletionCriterion::BlackboardKeyPresent { key, min_version } => {
            let (Some(store), Some(project_id)) = (ctx.store, ctx.project_id) else {
                return CriterionResult {
                    index,
                    kind: "blackboard_key_present".into(),
                    passed: false,
                    detail: "blackboard store/project_id unavailable for evaluation".into(),
                    symlink_escape: false,
                };
            };
            let ns = project_namespace(project_id);
            match store.get_blackboard(&ns, key) {
                Ok(Some(entry)) => {
                    let req_ver = min_version.unwrap_or(0);
                    let passed = entry.version >= req_ver;
                    CriterionResult {
                        index,
                        kind: "blackboard_key_present".into(),
                        passed,
                        detail: format!(
                            "blackboard '{ns}:{key}' version={} (required>={req_ver})",
                            entry.version
                        ),
                        symlink_escape: false,
                    }
                }
                Ok(None) => CriterionResult {
                    index,
                    kind: "blackboard_key_present".into(),
                    passed: false,
                    detail: format!("blackboard key '{ns}:{key}' not found"),
                    symlink_escape: false,
                },
                Err(err) => CriterionResult {
                    index,
                    kind: "blackboard_key_present".into(),
                    passed: false,
                    detail: format!("blackboard lookup failed for '{ns}:{key}': {err}"),
                    symlink_escape: false,
                },
            }
        }
        CompletionCriterion::CleanGitStatus => {
            match run_git(Some(ctx.worktree_path), &["status", "--porcelain"]) {
                Ok(out) => {
                    let body = String::from_utf8_lossy(&out.stdout);
                    let clean = body.trim().is_empty();
                    CriterionResult {
                        index,
                        kind: "clean_git_status".into(),
                        passed: clean,
                        detail: if clean {
                            "git working tree is clean".into()
                        } else {
                            format!("git working tree is dirty: {}", body.trim())
                        },
                        symlink_escape: false,
                    }
                }
                Err(err) => CriterionResult {
                    index,
                    kind: "clean_git_status".into(),
                    passed: false,
                    detail: format!("git status failed: {err}"),
                    symlink_escape: false,
                },
            }
        }
        CompletionCriterion::MaxDiffLines { max_lines } => {
            match count_diff_lines(ctx.worktree_path, ctx.audit_base_commit_sha) {
                Ok(total) => {
                    let passed = total <= u64::from(*max_lines);
                    CriterionResult {
                        index,
                        kind: "max_diff_lines".into(),
                        passed,
                        detail: format!("total diff lines={total}, max_lines={max_lines}"),
                        symlink_escape: false,
                    }
                }
                Err(msg) => CriterionResult {
                    index,
                    kind: "max_diff_lines".into(),
                    passed: false,
                    detail: msg,
                    symlink_escape: false,
                },
            }
        }
    }
}

fn count_diff_lines(worktree_path: &Path, base_commit_sha: Option<&str>) -> Result<u64, String> {
    let base_ref = base_commit_sha.unwrap_or("HEAD");
    let numstat = run_git(Some(worktree_path), &["diff", "--numstat", base_ref])
        .map_err(|e| format!("git diff --numstat failed: {e}"))?;
    let mut total: u64 = 0;
    for line in String::from_utf8_lossy(&numstat.stdout).lines() {
        let mut cols = line.split('\t');
        let added = cols.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let removed = cols.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        total = total.saturating_add(added).saturating_add(removed);
    }

    // Also include untracked text files so newly added files count against MaxDiffLines.
    let untracked = run_git(
        Some(worktree_path),
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .map_err(|e| format!("git ls-files failed: {e}"))?;
    for rel in String::from_utf8_lossy(&untracked.stdout).split('\0') {
        if rel.is_empty() {
            continue;
        }
        if let Ok(full) = resolve_contained_path(worktree_path, rel)
            && let Ok(bytes) = fs::read(&full)
        {
            let lines = bytes.iter().filter(|&&b| b == b'\n').count() as u64
                + u64::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
            total = total.saturating_add(lines);
        }
    }
    Ok(total)
}
