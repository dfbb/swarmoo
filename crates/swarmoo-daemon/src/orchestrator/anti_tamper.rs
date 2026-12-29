use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use swarmoo_core::{
    CompletionCriterion, RatchetResult, RatchetSpec, ResolvedCapabilityBundle,
};
use swarmoo_store::SwarmooStore;
use swarmoo_worktree::{resolve_contained_path, run_git};

use crate::lease::{glob_match, normalize_rel_path};
use crate::orchestrator::criteria::{CRITERION_RATCHET_ID, CriterionEvalCtx, evaluate_criteria};
use crate::ratchet::{
    FileSnapshot, PROTECTED_SWARMOO_RATCHET_ID, RatchetExecReq, RatchetExecutor,
    SkillScriptTrustMap, UNTRUSTED_SKILL_SCRIPT_RATCHET_ID, WRITE_ALLOWLIST_RATCHET_ID,
    check_changed_paths_allowlist, find_swarmoo_symlink, format_ratchet_command,
};

pub const PROTECTED_PATHS_RATCHET_ID: &str = "__protected_paths__";
pub const SYMLINK_ESCAPE_RATCHET_ID: &str = "__symlink_escape__";
pub const TEST_ANTI_TAMPER_RATCHET_ID: &str = "__test_anti_tamper__";

const SKIP_MARKERS: &[&str] = &[
    "#[ignore]",
    "#[ignore =",
    "#[ignore(",
    ".skip(",
    "xit(",
    "xdescribe(",
    "@pytest.mark.skip",
    "t.Skip(",
];

const RUST_SKIP_MARKERS: &[&str] = &["#[ignore]", "#[ignore =", "#[ignore("];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestModificationFlag {
    pub modified_test_files: Vec<String>,
    pub removed_or_altered_symbols: Vec<String>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionResult {
    pub index: usize,
    pub kind: String,
    pub passed: bool,
    pub detail: String,
    pub symlink_escape: bool,
}

pub struct Layer1AuditReq<'a> {
    pub bundle: &'a ResolvedCapabilityBundle,
    pub extra_ratchets: &'a [RatchetSpec],
    pub worktree_path: &'a Path,
    pub primary_repo: &'a Path,
    pub audit_base_commit_sha: Option<&'a str>,
    pub write_allowlist: &'a [String],
    pub protected_paths: &'a [String],
    pub allow_test_modification: bool,
    pub pre_snapshot: Option<&'a FileSnapshot>,
    pub trust_map: &'a SkillScriptTrustMap,
    pub criteria: &'a [CompletionCriterion],
    pub store: Option<&'a SwarmooStore>,
    pub project_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer1AuditOutcome {
    pub passed: bool,
    pub changed_paths: Vec<String>,
    pub results: Vec<RatchetResult>,
    pub criterion_results: Vec<CriterionResult>,
    pub untrusted_skill_id: Option<String>,
    pub protected_swarmoo_violations: Vec<String>,
    pub protected_path_violations: Vec<String>,
    pub allowlist_violations: Vec<String>,
    pub symlink_violations: Vec<String>,
    pub test_tamper_violations: Vec<String>,
    pub test_modification_flag: Option<TestModificationFlag>,
}

impl Layer1AuditOutcome {
    fn fail(changed_paths: Vec<String>, result: RatchetResult) -> Self {
        Self {
            passed: false,
            changed_paths,
            results: vec![result],
            criterion_results: Vec::new(),
            untrusted_skill_id: None,
            protected_swarmoo_violations: Vec::new(),
            protected_path_violations: Vec::new(),
            allowlist_violations: Vec::new(),
            symlink_violations: Vec::new(),
            test_tamper_violations: Vec::new(),
            test_modification_flag: None,
        }
    }
}

#[derive(Debug, Default)]
struct ChangeSet {
    changed_paths: Vec<String>,
    deleted_paths: BTreeSet<String>,
}

/// Runs the full Layer 1 deterministic audit:
/// per-unit baseline diff enumeration (including rename both-ends, deletes, untracked),
/// canonical symlink containment, `.swarmoo/**` and `protected_paths` locks, `write_allowlist`,
/// pre-existing test Anti-Tamper Guard, frozen Ratchets (with skill script SHA-256 gate),
/// and deterministic `CompletionCriterion` evaluation.
pub async fn execute_layer1_audit(
    executor: &RatchetExecutor,
    req: &Layer1AuditReq<'_>,
) -> Layer1AuditOutcome {
    // 1. Pre-ratchet workspace integrity checks (fast-fail before spending compute).
    let (changes, pre_flag) = match check_workspace_integrity(req) {
        Ok(v) => v,
        Err(fail) => return fail,
    };

    // 2. Fail-closed untrusted skill script SHA-256 gate and contained working_subdir check.
    let all_ratchets: Vec<&RatchetSpec> = req
        .bundle
        .ratchets
        .iter()
        .chain(req.extra_ratchets.iter())
        .collect();
    let mut results = Vec::new();
    for ratchet in &all_ratchets {
        let exec_cwd = match resolve_contained_subdir(req.worktree_path, ratchet.working_subdir.as_deref()) {
            Ok(dir) => dir,
            Err((is_escape, msg)) => {
                let ratchet_id = if is_escape {
                    SYMLINK_ESCAPE_RATCHET_ID.to_string()
                } else {
                    ratchet.id.clone()
                };
                let mut out = Layer1AuditOutcome::fail(
                    changes.changed_paths.clone(),
                    daemon_fail_result(&ratchet_id, &format_ratchet_command(ratchet), msg.clone()),
                );
                if is_escape {
                    out.symlink_violations.push(msg);
                }
                out.test_modification_flag = pre_flag;
                return out;
            }
        };
        if let Some(skill_id) = executor.check_untrusted_skill_script(
            ratchet,
            &exec_cwd,
            req.primary_repo,
            req.trust_map,
        ) {
            let mut out = Layer1AuditOutcome::fail(
                changes.changed_paths.clone(),
                daemon_fail_result(
                    UNTRUSTED_SKILL_SCRIPT_RATCHET_ID,
                    &format_ratchet_command(ratchet),
                    format!("blocked untrusted or digest-mismatched skill script for '{skill_id}'"),
                ),
            );
            out.untrusted_skill_id = Some(skill_id);
            out.test_modification_flag = pre_flag;
            return out;
        }
    }

    // 3. Execute frozen ratchets sequentially.
    for ratchet in &all_ratchets {
        let exec_cwd = resolve_contained_subdir(req.worktree_path, ratchet.working_subdir.as_deref())
            .unwrap_or_else(|_| req.worktree_path.to_path_buf());
        let timeout = Duration::from_secs(ratchet.timeout_secs.max(1));
        let res = executor
            .runner()
            .run_ratchet(RatchetExecReq {
                ratchet: (*ratchet).clone(),
                cwd: exec_cwd,
                timeout,
            })
            .await;
        let ok = res.exit_code == 0 && !res.timed_out;
        results.push(res);
        if !ok {
            return Layer1AuditOutcome {
                passed: false,
                changed_paths: changes.changed_paths,
                results,
                criterion_results: Vec::new(),
                untrusted_skill_id: None,
                protected_swarmoo_violations: Vec::new(),
                protected_path_violations: Vec::new(),
                allowlist_violations: Vec::new(),
                symlink_violations: Vec::new(),
                test_tamper_violations: Vec::new(),
                test_modification_flag: pre_flag,
            };
        }
    }

    // 4. Post-ratchet integrity re-check so ratchets cannot tamper with protected files/tests.
    let (post_changes, post_flag) = match check_workspace_integrity(req) {
        Ok(v) => v,
        Err(mut fail) => {
            let mut merged = results;
            merged.extend(fail.results);
            fail.results = merged;
            return fail;
        }
    };

    // 5. Evaluate objective CompletionCriteria deterministically (with symlink containment).
    let criterion_results = evaluate_criteria(
        req.criteria,
        &CriterionEvalCtx {
            worktree_path: req.worktree_path,
            audit_base_commit_sha: req.audit_base_commit_sha,
            ratchet_results: &results,
            store: req.store,
            project_id: req.project_id,
        },
    );
    let mut symlink_violations = Vec::new();
    let failed_criteria: Vec<String> = criterion_results
        .iter()
        .filter(|c| !c.passed)
        .map(|c| {
            if c.symlink_escape {
                symlink_violations.push(c.detail.clone());
            }
            format!("[{} #{}] {}", c.kind, c.index, c.detail)
        })
        .collect();
    let passed = failed_criteria.is_empty();
    if !passed {
        results.push(daemon_fail_result(
            if symlink_violations.is_empty() {
                CRITERION_RATCHET_ID
            } else {
                SYMLINK_ESCAPE_RATCHET_ID
            },
            "evaluate_criteria",
            failed_criteria.join("; "),
        ));
    }

    Layer1AuditOutcome {
        passed,
        changed_paths: post_changes.changed_paths,
        results,
        criterion_results,
        untrusted_skill_id: None,
        protected_swarmoo_violations: Vec::new(),
        protected_path_violations: Vec::new(),
        allowlist_violations: Vec::new(),
        symlink_violations,
        test_tamper_violations: Vec::new(),
        test_modification_flag: post_flag.or(pre_flag),
    }
}

fn check_workspace_integrity(
    req: &Layer1AuditReq<'_>,
) -> Result<(ChangeSet, Option<TestModificationFlag>), Layer1AuditOutcome> {
    if let Some(sym_rel) = find_swarmoo_symlink(req.worktree_path) {
        let mut out = Layer1AuditOutcome::fail(
            vec![sym_rel.clone()],
            daemon_fail_result(
                PROTECTED_SWARMOO_RATCHET_ID,
                "check_swarmoo_symlink",
                format!("symlink detected under protected .swarmoo/** path: {sym_rel}"),
            ),
        );
        out.protected_swarmoo_violations.push(sym_rel.clone());
        out.symlink_violations.push(sym_rel);
        return Err(out);
    }

    let changes = match enumerate_changes(req.worktree_path, req.audit_base_commit_sha, req.pre_snapshot) {
        Ok(c) => c,
        Err(msg) => {
            return Err(Layer1AuditOutcome::fail(
                Vec::new(),
                daemon_fail_result(WRITE_ALLOWLIST_RATCHET_ID, "enumerate_changes", msg),
            ));
        }
    };

    // Canonical symlink containment check for every changed path.
    let mut symlink_violations = Vec::new();
    for rel in &changes.changed_paths {
        if let Err(err) = resolve_contained_path(req.worktree_path, rel) {
            symlink_violations.push(format!("{rel}: {err}"));
        }
    }
    if !symlink_violations.is_empty() {
        let summary = format!(
            "symlink containment violation: {}",
            symlink_violations.join("; ")
        );
        let mut out = Layer1AuditOutcome::fail(
            changes.changed_paths,
            daemon_fail_result(SYMLINK_ESCAPE_RATCHET_ID, "check_symlink_containment", summary),
        );
        out.symlink_violations = symlink_violations;
        return Err(out);
    }

    // Unconditional `.swarmoo/**` lock + `write_allowlist`.
    let allow_verdict = check_changed_paths_allowlist(&changes.changed_paths, req.write_allowlist);
    if !allow_verdict.protected_swarmoo_violations.is_empty() {
        let violations = allow_verdict.protected_swarmoo_violations;
        let mut out = Layer1AuditOutcome::fail(
            changes.changed_paths,
            daemon_fail_result(
                PROTECTED_SWARMOO_RATCHET_ID,
                "check_write_allowlist",
                format!("protected .swarmoo/** paths modified: {}", violations.join(", ")),
            ),
        );
        out.protected_swarmoo_violations = violations;
        return Err(out);
    }

    // `protected_paths` lock (covers added, modified, deleted, rename old+new, untracked).
    let protected_violations = check_protected_paths(&changes.changed_paths, req.protected_paths);
    if !protected_violations.is_empty() {
        let mut out = Layer1AuditOutcome::fail(
            changes.changed_paths,
            daemon_fail_result(
                PROTECTED_PATHS_RATCHET_ID,
                "check_protected_paths",
                format!(
                    "protected paths modified: {}",
                    protected_violations.join(", ")
                ),
            ),
        );
        out.protected_path_violations = protected_violations;
        return Err(out);
    }

    if !allow_verdict.allowlist_violations.is_empty() {
        let violations = allow_verdict.allowlist_violations;
        let mut out = Layer1AuditOutcome::fail(
            changes.changed_paths,
            daemon_fail_result(
                WRITE_ALLOWLIST_RATCHET_ID,
                "check_write_allowlist",
                format!("out-of-allowlist files modified: {}", violations.join(", ")),
            ),
        );
        out.allowlist_violations = violations;
        return Err(out);
    }

    // Pre-existing test Anti-Tamper Guard.
    let (tamper_violations, flag) = inspect_test_tampering(
        req.worktree_path,
        req.audit_base_commit_sha,
        &changes,
        req.pre_snapshot.is_some(),
    );
    if !req.allow_test_modification && !tamper_violations.is_empty() {
        let mut out = Layer1AuditOutcome::fail(
            changes.changed_paths,
            daemon_fail_result(
                TEST_ANTI_TAMPER_RATCHET_ID,
                "test_anti_tamper_guard",
                format!(
                    "pre-existing test tampering detected: {}",
                    tamper_violations.join("; ")
                ),
            ),
        );
        out.test_tamper_violations = tamper_violations;
        out.test_modification_flag = flag;
        return Err(out);
    }

    let final_flag = if req.allow_test_modification {
        flag
    } else {
        None
    };
    Ok((changes, final_flag))
}

fn enumerate_changes(
    worktree_path: &Path,
    base_commit_sha: Option<&str>,
    pre_snapshot: Option<&FileSnapshot>,
) -> Result<ChangeSet, String> {
    if let Some(before) = pre_snapshot {
        let after = FileSnapshot::capture(worktree_path)
            .map_err(|e| format!("failed to capture post-run snapshot: {e}"))?;
        let changed_paths = before.diff_changed_files(&after);
        let deleted_paths = before
            .files
            .keys()
            .filter(|k| !after.files.contains_key(*k))
            .cloned()
            .collect();
        return Ok(ChangeSet {
            changed_paths,
            deleted_paths,
        });
    }

    let mut changed = BTreeSet::new();
    let mut deleted = BTreeSet::new();

    let status_out = run_git(
        Some(worktree_path),
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .map_err(|e| format!("git status failed: {e}"))?;
    parse_porcelain_z(&String::from_utf8_lossy(&status_out.stdout), &mut changed, &mut deleted);

    let base_owned = base_commit_sha.map(str::to_string);
    let diff_args: Vec<&str> = match base_owned.as_deref() {
        Some(base) => vec!["diff", "--name-status", "-z", "--find-renames", base],
        None => vec!["diff", "--name-status", "-z", "--find-renames", "HEAD"],
    };
    let diff_out = run_git(Some(worktree_path), &diff_args)
        .map_err(|e| format!("git diff --name-status failed: {e}"))?;
    parse_name_status_z(&String::from_utf8_lossy(&diff_out.stdout), &mut changed, &mut deleted);

    Ok(ChangeSet {
        changed_paths: changed.into_iter().collect(),
        deleted_paths: deleted,
    })
}

fn parse_porcelain_z(raw: &str, changed: &mut BTreeSet<String>, deleted: &mut BTreeSet<String>) {
    let mut parts = raw.split('\0');
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let bytes = entry.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path = normalize_rel_path(&entry[3..]);
        if !path.is_empty() {
            changed.insert(path.clone());
            if x == 'D' || y == 'D' {
                deleted.insert(path);
            }
        }
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            if let Some(orig_raw) = parts.next() {
                let orig = normalize_rel_path(orig_raw);
                if !orig.is_empty() {
                    changed.insert(orig.clone());
                    if x == 'R' || y == 'R' {
                        deleted.insert(orig);
                    }
                }
            }
        }
    }
}

fn parse_name_status_z(raw: &str, changed: &mut BTreeSet<String>, deleted: &mut BTreeSet<String>) {
    let mut parts = raw.split('\0');
    while let Some(status) = parts.next() {
        if status.is_empty() {
            continue;
        }
        let code = status.as_bytes()[0] as char;
        match code {
            'R' | 'C' => {
                let Some(old_raw) = parts.next() else { break };
                let Some(new_raw) = parts.next() else { break };
                let old_path = normalize_rel_path(old_raw);
                let new_path = normalize_rel_path(new_raw);
                if !old_path.is_empty() {
                    changed.insert(old_path.clone());
                    if code == 'R' {
                        deleted.insert(old_path);
                    }
                }
                if !new_path.is_empty() {
                    changed.insert(new_path);
                }
            }
            'D' => {
                let Some(path_raw) = parts.next() else { break };
                let path = normalize_rel_path(path_raw);
                if !path.is_empty() {
                    changed.insert(path.clone());
                    deleted.insert(path);
                }
            }
            _ => {
                let Some(path_raw) = parts.next() else { break };
                let path = normalize_rel_path(path_raw);
                if !path.is_empty() {
                    changed.insert(path);
                }
            }
        }
    }
}

fn check_protected_paths(changed_paths: &[String], protected_paths: &[String]) -> Vec<String> {
    let normalized: Vec<String> = protected_paths
        .iter()
        .map(|p| normalize_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut violations = Vec::new();
    for raw in changed_paths {
        let rel = normalize_rel_path(raw);
        let hit = normalized.iter().any(|pat| {
            let trimmed = pat.trim_end_matches('/');
            rel == trimmed
                || rel.starts_with(&format!("{trimmed}/"))
                || glob_match(pat, &rel)
        });
        if hit {
            violations.push(rel);
        }
    }
    violations.sort();
    violations.dedup();
    violations
}

fn inspect_test_tampering(
    worktree_path: &Path,
    base_commit_sha: Option<&str>,
    changes: &ChangeSet,
    is_non_git: bool,
) -> (Vec<String>, Option<TestModificationFlag>) {
    let mut modified_test_files = BTreeSet::new();
    let mut symbols = BTreeSet::new();
    let mut reasons = Vec::new();
    let mut violations = Vec::new();

    for path in &changes.changed_paths {
        if is_test_path(path) {
            modified_test_files.insert(path.clone());
        }
    }

    for del in &changes.deleted_paths {
        if is_test_path(del) {
            modified_test_files.insert(del.clone());
            symbols.insert(del.clone());
            let msg = format!("deleted pre-existing test file: {del}");
            reasons.push(msg.clone());
            violations.push(msg);
        }
    }

    if is_non_git {
        for rel in &changes.changed_paths {
            if !is_test_path(rel) || changes.deleted_paths.contains(rel) {
                continue;
            }
            if let Ok(full) = resolve_contained_path(worktree_path, rel)
                && let Ok(content) = fs::read_to_string(&full)
            {
                for marker in SKIP_MARKERS {
                    if content.contains(marker) {
                        let msg = format!("skip marker '{marker}' found in {rel}");
                        reasons.push(msg.clone());
                        violations.push(msg);
                    }
                }
            }
        }
    } else {
        let base_ref = base_commit_sha.unwrap_or("HEAD");
        if let Ok(out) = run_git(Some(worktree_path), &["diff", "-U3", base_ref]) {
            let diff_text = String::from_utf8_lossy(&out.stdout);
            analyze_unified_diff_for_test_tampering(
                &diff_text,
                &mut modified_test_files,
                &mut symbols,
                &mut reasons,
                &mut violations,
            );
        }
        for rel in &changes.changed_paths {
            if changes.deleted_paths.contains(rel) || !rel.ends_with(".rs") {
                continue;
            }
            let Ok(base_out) = run_git(Some(worktree_path), &["show", &format!("{base_ref}:{rel}")])
            else {
                continue;
            };
            let base_src = String::from_utf8_lossy(&base_out.stdout);
            let Ok(full) = resolve_contained_path(worktree_path, rel) else {
                continue;
            };
            let Ok(curr_src) = fs::read_to_string(&full) else {
                continue;
            };
            compare_rust_test_bodies(
                rel,
                &base_src,
                &curr_src,
                &mut modified_test_files,
                &mut symbols,
                &mut reasons,
                &mut violations,
            );
        }
    }

    let flag = if modified_test_files.is_empty() && violations.is_empty() {
        None
    } else {
        Some(TestModificationFlag {
            modified_test_files: modified_test_files.into_iter().collect(),
            removed_or_altered_symbols: symbols.into_iter().collect(),
            reasons,
        })
    };
    (violations, flag)
}

fn analyze_unified_diff_for_test_tampering(
    diff_text: &str,
    modified_test_files: &mut BTreeSet<String>,
    symbols: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
    violations: &mut Vec<String>,
) {
    let mut files: Vec<(String, Vec<Vec<&str>>)> = Vec::new();
    let mut removed_tests: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut added_tests: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut rust_test_files: BTreeSet<String> = BTreeSet::new();

    for line in diff_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some((_a, b)) = rest.split_once(" b/") {
                files.push((normalize_rel_path(b), Vec::new()));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let norm = normalize_rel_path(rest);
            if let Some(last) = files.last_mut()
                && last.1.is_empty()
            {
                last.0 = norm;
            } else {
                files.push((norm, Vec::new()));
            }
            continue;
        }
        if line.starts_with("+++ ") || line.starts_with("--- ") {
            continue;
        }
        let Some((_, hunks)) = files.last_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            hunks.push(Vec::new());
            continue;
        }
        if hunks.is_empty() {
            hunks.push(Vec::new());
        }
        if let Some(hunk) = hunks.last_mut() {
            hunk.push(line);
        }
    }

    for (file, hunks) in files {
        let is_path_test = is_test_path(&file);
        for hunk in hunks {
            // Recognize Rust test attributes on context lines (`' '`) as well as `+`/`-` lines,
            // even when `#[ignore]` is inserted immediately above `#[test]`.
            let mut rust_hunk_active = hunk.iter().any(|l| {
                l.strip_prefix('+')
                    .or_else(|| l.strip_prefix('-'))
                    .or_else(|| l.strip_prefix(' '))
                    .is_some_and(|body| is_test_attr_or_marker(body.trim()))
            });
            for line in hunk {
                if let Some(added) = line.strip_prefix('+') {
                    let trimmed = added.trim();
                    if is_test_attr_or_marker(trimmed) {
                        rust_hunk_active = true;
                        rust_test_files.insert(file.clone());
                        modified_test_files.insert(file.clone());
                    }
                    let in_test =
                        is_path_test || rust_hunk_active || rust_test_files.contains(&file);
                    if in_test {
                        let markers: &[&str] = if is_path_test {
                            SKIP_MARKERS
                        } else if rust_hunk_active {
                            RUST_SKIP_MARKERS
                        } else {
                            &[]
                        };
                        for marker in markers {
                            if trimmed.contains(marker) {
                                modified_test_files.insert(file.clone());
                                symbols.insert((*marker).to_string());
                                let msg = format!("added skip marker '{marker}' in {file}");
                                reasons.push(msg.clone());
                                violations.push(msg);
                            }
                        }
                        if is_commented_out_test(trimmed) {
                            modified_test_files.insert(file.clone());
                            let msg = format!("commented-out test in {file}: {trimmed}");
                            reasons.push(msg.clone());
                            violations.push(msg);
                        }
                        if let Some(sym) = extract_test_symbol(trimmed) {
                            *added_tests
                                .entry(file.clone())
                                .or_default()
                                .entry(sym)
                                .or_insert(0) += 1;
                        }
                        if looks_like_emptied_test_fn(trimmed) {
                            modified_test_files.insert(file.clone());
                            let msg = format!("emptied test function in {file}: {trimmed}");
                            reasons.push(msg.clone());
                            violations.push(msg);
                        }
                    }
                } else if let Some(removed) = line.strip_prefix('-') {
                    let trimmed = removed.trim();
                    if is_test_attr_or_marker(trimmed) {
                        rust_hunk_active = true;
                        rust_test_files.insert(file.clone());
                        modified_test_files.insert(file.clone());
                    }
                    let in_test =
                        is_path_test || rust_hunk_active || rust_test_files.contains(&file);
                    if in_test && let Some(sym) = extract_test_symbol(trimmed) {
                        modified_test_files.insert(file.clone());
                        *removed_tests
                            .entry(file.clone())
                            .or_default()
                            .entry(sym)
                            .or_insert(0) += 1;
                    }
                }
            }
        }
    }

    for (file, rem_map) in removed_tests {
        let add_map = added_tests.get(&file);
        for (sym, rem_count) in rem_map {
            let add_count = add_map.and_then(|m| m.get(&sym)).copied().unwrap_or(0);
            if rem_count > add_count {
                symbols.insert(sym.clone());
                let msg = format!("removed pre-existing test '{sym}' in {file}");
                reasons.push(msg.clone());
                violations.push(msg);
            }
        }
    }
}

struct RustTestFn {
    body: String,
    ignored: bool,
}

fn compare_rust_test_bodies(
    rel: &str,
    base_src: &str,
    curr_src: &str,
    modified_test_files: &mut BTreeSet<String>,
    symbols: &mut BTreeSet<String>,
    reasons: &mut Vec<String>,
    violations: &mut Vec<String>,
) {
    let is_path_test = is_test_path(rel);
    let base_tests = extract_rust_test_functions(base_src, is_path_test);
    if base_tests.is_empty() {
        return;
    }
    let curr_tests = extract_rust_test_functions(curr_src, is_path_test);
    for (name, base_fn) in base_tests {
        let Some(curr_fn) = curr_tests.get(&name) else {
            continue;
        };
        if !base_fn.ignored && curr_fn.ignored {
            modified_test_files.insert(rel.to_string());
            symbols.insert(format!("fn {name}"));
            let msg = format!("added #[ignore] to pre-existing test 'fn {name}' in {rel}");
            reasons.push(msg.clone());
            violations.push(msg);
        }
        let base_code = extract_rust_code_without_comments_strings_ws(&base_fn.body);
        let curr_code = extract_rust_code_without_comments_strings_ws(&curr_fn.body);
        if !base_code.is_empty() && curr_code.is_empty() {
            modified_test_files.insert(rel.to_string());
            symbols.insert(format!("fn {name}"));
            let msg = format!("emptied test body for 'fn {name}' in {rel}");
            reasons.push(msg.clone());
            violations.push(msg);
        } else if rust_code_has_assertion(&base_code) && !rust_code_has_assertion(&curr_code) {
            modified_test_files.insert(rel.to_string());
            symbols.insert(format!("fn {name}"));
            let msg = format!("stripped all assertions from test 'fn {name}' in {rel}");
            reasons.push(msg.clone());
            violations.push(msg);
        }
    }
}

fn rust_code_has_assertion(code: &str) -> bool {
    ["assert!", "debug_assert!", "assert_", "panic!", "unreachable!"]
        .iter()
        .any(|pat| code.contains(pat))
}

fn skip_rust_comment(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'/') {
        return None;
    }
    match bytes.get(i + 1) {
        Some(&b'/') => {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                j += 1;
            }
            Some(j)
        }
        Some(&b'*') => {
            let mut j = i + 2;
            let mut depth = 1usize;
            while j + 1 < bytes.len() && depth > 0 {
                if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                    depth += 1;
                    j += 2;
                } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            Some(j.min(bytes.len()))
        }
        _ => None,
    }
}

fn skip_rust_string_or_char(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes.get(i)? {
        b'"' => {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    return Some(j + 1);
                }
                j += 1;
            }
            Some(bytes.len())
        }
        b'r' => {
            let mut j = i + 1;
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) != Some(&b'"') {
                return None;
            }
            j += 1;
            while j < bytes.len() {
                if bytes[j] == b'"'
                    && j + 1 + hashes <= bytes.len()
                    && bytes[j + 1..j + 1 + hashes].iter().all(|&b| b == b'#')
                {
                    return Some(j + hashes + 1);
                }
                j += 1;
            }
            Some(bytes.len())
        }
        b'\'' => {
            if bytes.get(i + 1) == Some(&b'\\') {
                let end = (i + 8).min(bytes.len());
                for j in (i + 3)..end {
                    if bytes[j] == b'\'' {
                        return Some(j + 1);
                    }
                }
                None
            } else if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                Some(i + 3)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn skip_rust_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if let Some(next) = skip_rust_comment(bytes, i) {
            i = next;
        } else {
            break;
        }
    }
    i
}

fn find_matching_rust_delim(bytes: &[u8], open_idx: usize, open: u8, close: u8) -> Option<usize> {
    if bytes.get(open_idx) != Some(&open) {
        return None;
    }
    let mut depth = 1usize;
    let mut i = open_idx + 1;
    while i < bytes.len() {
        if let Some(next) = skip_rust_comment(bytes, i) {
            i = next;
            continue;
        }
        if let Some(next) = skip_rust_string_or_char(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == open {
            depth += 1;
        } else if bytes[i] == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn read_rust_ident(src: &str, i: usize) -> (&str, usize) {
    let bytes = src.as_bytes();
    let mut j = i;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    (&src[i..j], j)
}

fn extract_rust_code_without_comments_strings_ws(body: &str) -> String {
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(next) = skip_rust_comment(bytes, i) {
            i = next;
            continue;
        }
        if let Some(next) = skip_rust_string_or_char(bytes, i) {
            out.push_str("\"\"");
            i = next;
            continue;
        }
        let ch = body[i..].chars().next().expect("valid utf-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_rust_test_functions(src: &str, is_path_test: bool) -> BTreeMap<String, RustTestFn> {
    let bytes = src.as_bytes();
    let mut out = BTreeMap::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut mod_stack: Vec<(usize, String)> = Vec::new();
    let mut brace_depth = 0usize;
    let mut pending_test_attr = false;
    let mut pending_ignored = false;
    let mut i = 0usize;

    while i < bytes.len() {
        i = skip_rust_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            break;
        }
        if let Some(next) = skip_rust_string_or_char(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'[') {
            if let Some(close) = find_matching_rust_delim(bytes, i + 1, b'[', b']') {
                let attr = src[i..=close].trim();
                if attr.starts_with("#[test]")
                    || attr.starts_with("#[tokio::test")
                    || attr.starts_with("#[async_std::test")
                {
                    pending_test_attr = true;
                }
                if RUST_SKIP_MARKERS.iter().any(|m| attr.starts_with(m)) {
                    pending_ignored = true;
                }
                i = close + 1;
                continue;
            }
        }
        if bytes[i] == b'{' {
            brace_depth += 1;
            pending_test_attr = false;
            pending_ignored = false;
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            while mod_stack.last().is_some_and(|(d, _)| brace_depth < *d) {
                mod_stack.pop();
            }
            pending_test_attr = false;
            pending_ignored = false;
            i += 1;
            continue;
        }
        if bytes[i] == b';' {
            pending_test_attr = false;
            pending_ignored = false;
            i += 1;
            continue;
        }
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let (word, after_word) = read_rust_ident(src, i);
            i = after_word;
            match word {
                "mod" => {
                    let name_start = skip_rust_ws_and_comments(bytes, i);
                    let (mod_name, after_name) = read_rust_ident(src, name_start);
                    let brace_pos = skip_rust_ws_and_comments(bytes, after_name);
                    if !mod_name.is_empty() && bytes.get(brace_pos) == Some(&b'{') {
                        brace_depth += 1;
                        mod_stack.push((brace_depth, mod_name.to_string()));
                        i = brace_pos + 1;
                    } else {
                        i = after_name;
                    }
                    pending_test_attr = false;
                    pending_ignored = false;
                }
                "fn" => {
                    let name_start = skip_rust_ws_and_comments(bytes, i);
                    let (fn_name, after_name) = read_rust_ident(src, name_start);
                    let in_test_mod = mod_stack.iter().any(|(_, n)| n.contains("test"));
                    let is_test_fn = !fn_name.is_empty()
                        && (pending_test_attr
                            || ((is_path_test || in_test_mod) && fn_name.starts_with("test_")));
                    let was_ignored = pending_ignored;
                    pending_test_attr = false;
                    pending_ignored = false;
                    i = after_name;
                    if is_test_fn {
                        let mut paren_depth = 0usize;
                        let mut bracket_depth = 0usize;
                        let mut open_brace = None;
                        while i < bytes.len() {
                            if let Some(next) = skip_rust_comment(bytes, i) {
                                i = next;
                                continue;
                            }
                            if let Some(next) = skip_rust_string_or_char(bytes, i) {
                                i = next;
                                continue;
                            }
                            match bytes[i] {
                                b'(' => paren_depth += 1,
                                b')' => paren_depth = paren_depth.saturating_sub(1),
                                b'[' => bracket_depth += 1,
                                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                                    open_brace = Some(i);
                                    break;
                                }
                                b';' if paren_depth == 0 && bracket_depth == 0 => {
                                    break;
                                }
                                _ => {}
                            }
                            i += 1;
                        }
                        if let Some(start) = open_brace
                            && let Some(close) = find_matching_rust_delim(bytes, start, b'{', b'}')
                        {
                            let base_key = if mod_stack.is_empty() {
                                fn_name.to_string()
                            } else {
                                let prefix = mod_stack
                                    .iter()
                                    .map(|(_, n)| n.as_str())
                                    .collect::<Vec<_>>()
                                    .join("::");
                                format!("{prefix}::{fn_name}")
                            };
                            let count = counts.entry(base_key.clone()).or_insert(0);
                            *count += 1;
                            let key = if *count == 1 {
                                base_key
                            } else {
                                format!("{base_key}#{count}")
                            };
                            out.insert(
                                key,
                                RustTestFn {
                                    body: src[start + 1..close].to_string(),
                                    ignored: was_ignored,
                                },
                            );
                            i = close + 1;
                        }
                    }
                }
                "pub" => {
                    let next = skip_rust_ws_and_comments(bytes, i);
                    if bytes.get(next) == Some(&b'(')
                        && let Some(close) = find_matching_rust_delim(bytes, next, b'(', b')')
                    {
                        i = close + 1;
                    }
                }
                "async" | "unsafe" | "const" | "extern" => {}
                _ => {
                    pending_test_attr = false;
                    pending_ignored = false;
                }
            }
            continue;
        }
        i += 1;
    }

    out
}

pub fn is_test_path(rel: &str) -> bool {
    let norm = normalize_rel_path(rel);
    if norm == "tests" || norm.starts_with("tests/") || norm.contains("/tests/") {
        return true;
    }
    if norm.contains(".test.") || norm.contains(".spec.") {
        return true;
    }
    let file_name = norm.rsplit('/').next().unwrap_or(&norm);
    if let Some((stem, _ext)) = file_name.rsplit_once('.') {
        return stem.ends_with("_test");
    }
    false
}

fn is_test_attr_or_marker(trimmed: &str) -> bool {
    trimmed.starts_with("#[cfg(test)]")
        || trimmed.starts_with("#[test]")
        || trimmed.starts_with("#[tokio::test")
        || trimmed.starts_with("#[async_std::test")
}

fn is_commented_out_test(trimmed: &str) -> bool {
    let comment_body = trimmed
        .strip_prefix("//")
        .or_else(|| trimmed.strip_prefix('#'))
        .map(str::trim);
    let Some(body) = comment_body else {
        return false;
    };
    body.starts_with("#[test]")
        || body.starts_with("#[tokio::test")
        || body.starts_with("fn test_")
        || body.starts_with("async fn test_")
        || body.starts_with("def test_")
        || body.starts_with("func Test")
        || body.starts_with("it(")
        || body.starts_with("test(")
}

fn extract_test_symbol(trimmed: &str) -> Option<String> {
    if is_test_attr_or_marker(trimmed) {
        return Some(trimmed.to_string());
    }
    for prefix in ["pub fn ", "async fn ", "fn "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let name = rest.split(['(', '<', ' ']).next().unwrap_or("");
            if name.starts_with("test_") {
                return Some(format!("fn {name}"));
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("def ") {
        let name = rest.split(['(', ' ']).next().unwrap_or("");
        if name.starts_with("test_") {
            return Some(format!("def {name}"));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("func ") {
        let name = rest.split(['(', ' ']).next().unwrap_or("");
        if name.starts_with("Test") {
            return Some(format!("func {name}"));
        }
    }
    if trimmed.starts_with("it(") || trimmed.starts_with("test(") {
        return Some(trimmed.chars().take(60).collect());
    }
    None
}

fn looks_like_emptied_test_fn(trimmed: &str) -> bool {
    (trimmed.contains("fn test_") || trimmed.contains("func Test"))
        && (trimmed.ends_with("{}") || trimmed.ends_with("{ }"))
}

pub(crate) fn resolve_contained_subdir(
    worktree: &Path,
    subdir: Option<&str>,
) -> Result<std::path::PathBuf, (bool, String)> {
    let Some(raw) = subdir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(worktree.to_path_buf());
    };
    resolve_contained_path(worktree, raw).map_err(|e| (true, format!("invalid working_subdir '{raw}': {e}")))
}

fn daemon_fail_result(ratchet_id: &str, command: &str, summary: String) -> RatchetResult {
    RatchetResult {
        ratchet_id: ratchet_id.to_string(),
        command: command.to_string(),
        exit_code: -1,
        timed_out: false,
        duration_ms: 0,
        summary,
        verified_by_daemon: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_test_attribute_catches_added_ignore_without_production_skip_false_positive() {
        let diff_ignore_after = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,5 @@
 #[cfg(test)]
 mod tests {
     #[test]
+    #[ignore]
     fn verifies_auth() {
";
        let mut files = BTreeSet::new();
        let mut syms = BTreeSet::new();
        let mut reasons = Vec::new();
        let mut violations = Vec::new();
        analyze_unified_diff_for_test_tampering(
            diff_ignore_after,
            &mut files,
            &mut syms,
            &mut reasons,
            &mut violations,
        );
        assert!(files.contains("src/lib.rs"));
        assert!(
            violations.iter().any(|v| v.contains("#[ignore]")),
            "expected #[ignore] violation, got {violations:?}"
        );

        let diff_ignore_before = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,4 +10,5 @@
+    #[ignore = \"flaky\"]
     #[tokio::test]
     async fn verifies_async() {
";
        let mut files2 = BTreeSet::new();
        let mut syms2 = BTreeSet::new();
        let mut reasons2 = Vec::new();
        let mut violations2 = Vec::new();
        analyze_unified_diff_for_test_tampering(
            diff_ignore_before,
            &mut files2,
            &mut syms2,
            &mut reasons2,
            &mut violations2,
        );
        assert!(
            violations2.iter().any(|v| v.contains("#[ignore =")),
            "expected #[ignore =] violation, got {violations2:?}"
        );

        let prod_iter_skip = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,5 @@
 pub fn tail(xs: &[i32]) -> Vec<i32> {
+    xs.iter().copied().skip(1).collect()
 }
 #[cfg(test)]
 mod tests {}
";
        let mut files3 = BTreeSet::new();
        let mut syms3 = BTreeSet::new();
        let mut reasons3 = Vec::new();
        let mut violations3 = Vec::new();
        analyze_unified_diff_for_test_tampering(
            prod_iter_skip,
            &mut files3,
            &mut syms3,
            &mut reasons3,
            &mut violations3,
        );
        assert!(
            violations3.is_empty(),
            "unexpected violation for iterator .skip(1): {violations3:?}"
        );
    }

    #[test]
    fn compare_rust_test_bodies_catches_emptied_and_assertion_stripped_multiline_tests() {
        let base = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn emptied_case() {
        let v = 1 + 1;
        assert_eq!(v, 2);
    }

    #[tokio::test]
    async fn stripped_case() {
        let res = Ok::<i32, &str>(42);
        assert_eq!(res.unwrap(), 42);
    }

    #[test]
    fn updated_ok() {
        assert_eq!(1, 1);
    }
}
"#;
        let curr = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn emptied_case() {
        // deleted assertions
    }

    #[tokio::test]
    async fn stripped_case() {
        let _ = Ok::<i32, &str>(42);
    }

    #[test]
    fn updated_ok() {
        assert_eq!(2, 2);
    }
}
"#;
        let mut files = BTreeSet::new();
        let mut syms = BTreeSet::new();
        let mut reasons = Vec::new();
        let mut violations = Vec::new();
        compare_rust_test_bodies(
            "src/lib.rs",
            base,
            curr,
            &mut files,
            &mut syms,
            &mut reasons,
            &mut violations,
        );
        assert!(files.contains("src/lib.rs"));
        assert!(
            violations.iter().any(|v| v.contains("emptied_case")),
            "expected emptied_case violation, got {violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains("stripped_case")),
            "expected stripped_case violation, got {violations:?}"
        );
        assert!(
            !violations.iter().any(|v| v.contains("updated_ok")),
            "did not expect updated_ok violation, got {violations:?}"
        );
    }
}
