use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use swarmoo_core::{LandingStatus, MergePolicy, SwarmooPaths};
use walkdir::WalkDir;

use crate::error::WorktreeError;

/// Mandatory Git config overrides that neutralize untrusted repo hooks and fsmonitor daemons.
pub const SAFE_GIT_ARGS: [&str; 4] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingWorktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCreateOptions {
    pub project_id: String,
    pub slug: String,
    pub primary_repo: PathBuf,
    pub branch: Option<String>,
    pub base_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHandle {
    pub project_id: String,
    pub slug: String,
    pub path: PathBuf,
    pub branch: String,
    pub primary_repo: PathBuf,
}

#[derive(Debug, Clone)]
pub struct WorktreeManager {
    paths: SwarmooPaths,
}

impl WorktreeManager {
    pub fn new(paths: SwarmooPaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &SwarmooPaths {
        &self.paths
    }

    pub fn create(&self, opts: &WorktreeCreateOptions) -> Result<WorktreeHandle, WorktreeError> {
        validate_segment("project_id", &opts.project_id)?;
        validate_segment("slug", &opts.slug)?;

        let branch = match &opts.branch {
            Some(b) if !b.trim().is_empty() => b.clone(),
            _ => format!("swarmoo/{}", branch_to_path_slug(&opts.slug)),
        };
        let base_ref = if opts.base_ref.trim().is_empty() {
            "HEAD"
        } else {
            opts.base_ref.as_str()
        };

        let target_path = self.paths.worktree_dir(&opts.project_id, &opts.slug);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Reuse an already-registered worktree at the target path when it matches this repo.
        let existing = self.list(&opts.primary_repo)?;
        let target_canon = canonical_or_original(&target_path);
        if let Some(entry) = existing
            .iter()
            .find(|w| canonical_or_original(&w.path) == target_canon)
        {
            if entry.branch.as_deref() == Some(branch.as_str()) && target_path.exists() {
                return Ok(WorktreeHandle {
                    project_id: opts.project_id.clone(),
                    slug: opts.slug.clone(),
                    path: target_path,
                    branch,
                    primary_repo: opts.primary_repo.clone(),
                });
            }
            if entry.is_prunable {
                self.prune(&opts.primary_repo)?;
            }
        }

        if target_path.exists() && !existing.iter().any(|w| canonical_or_original(&w.path) == target_canon) {
            return Err(WorktreeError::InvalidInput(format!(
                "worktree target path already exists and is not registered: {}",
                target_path.display()
            )));
        }

        let target_str = target_path.to_string_lossy().into_owned();
        if local_branch_exists(&opts.primary_repo, &branch)? {
            run_git(
                Some(&opts.primary_repo),
                &["worktree", "add", &target_str, &branch],
            )?;
        } else {
            run_git(
                Some(&opts.primary_repo),
                &["worktree", "add", "-b", &branch, &target_str, base_ref],
            )?;
        }

        Ok(WorktreeHandle {
            project_id: opts.project_id.clone(),
            slug: opts.slug.clone(),
            path: target_path,
            branch,
            primary_repo: opts.primary_repo.clone(),
        })
    }

    pub fn list(&self, primary_repo: &Path) -> Result<Vec<ExistingWorktree>, WorktreeError> {
        list_worktrees(primary_repo)
    }

    pub fn prune(&self, primary_repo: &Path) -> Result<(), WorktreeError> {
        run_git(Some(primary_repo), &["worktree", "prune"])?;
        Ok(())
    }

    /// Merges a worker branch into the primary repository's current HEAD.
    /// Returns `Ok(true)` if new commits were merged, `Ok(false)` if the branch
    /// had no commits ahead of HEAD, or `Err(WorktreeError::MergeConflict)` after
    /// aborting cleanly on conflict.
    pub fn merge_branch(
        &self,
        primary_repo: &Path,
        branch: &str,
        commit_msg: &str,
    ) -> Result<bool, WorktreeError> {
        let branch = branch.trim();
        if branch.is_empty() || branch == "HEAD" {
            return Ok(false);
        }
        if !local_branch_exists(primary_repo, branch)? {
            return Ok(false);
        }
        let head_branch = run_git(Some(primary_repo), &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        if head_branch.as_deref() == Some(branch) {
            return Ok(false);
        }
        let range = format!("HEAD..{branch}");
        let ahead = run_git(Some(primary_repo), &["rev-list", "--count", &range])?;
        let count: usize = String::from_utf8_lossy(&ahead.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        if count == 0 {
            return Ok(false);
        }
        match run_git(
            Some(primary_repo),
            &["merge", "--no-ff", "--no-edit", "-m", commit_msg, branch],
        ) {
            Ok(_) => Ok(true),
            Err(WorktreeError::Git(msg)) => {
                let _ = run_git(Some(primary_repo), &["merge", "--abort"]);
                Err(WorktreeError::MergeConflict(msg))
            }
            Err(other) => Err(other),
        }
    }

    /// Creates or reuses the persistent orchestration integration worktree
    /// `worktrees/<project_id>/orch-<run_id>` on branch `swarmoo/orch/<run_id>`.
    pub fn ensure_orchestration_worktree(
        &self,
        project_id: &str,
        run_id: &str,
        primary_repo: &Path,
        base_ref: &str,
    ) -> Result<WorktreeHandle, WorktreeError> {
        validate_segment("project_id", project_id)?;
        validate_segment("run_id", run_id)?;
        let slug = format!("orch-{run_id}");
        let branch = orchestration_branch(run_id);
        self.create(&WorktreeCreateOptions {
            project_id: project_id.to_string(),
            slug,
            primary_repo: primary_repo.to_path_buf(),
            branch: Some(branch),
            base_ref: base_ref.to_string(),
        })
    }

    /// Forks a temporary child branch worktree from the current tip of an integration worktree.
    pub fn create_child_worktree(
        &self,
        integration: &WorktreeHandle,
        child_slug: &str,
        branch: &str,
    ) -> Result<WorktreeHandle, WorktreeError> {
        validate_segment("child_slug", child_slug)?;
        if branch.trim().is_empty() {
            return Err(WorktreeError::InvalidInput("branch cannot be empty".into()));
        }
        let tip_out = run_git(Some(&integration.path), &["rev-parse", "HEAD"])?;
        let tip_sha = String::from_utf8_lossy(&tip_out.stdout).trim().to_string();
        self.create(&WorktreeCreateOptions {
            project_id: integration.project_id.clone(),
            slug: child_slug.to_string(),
            primary_repo: integration.primary_repo.clone(),
            branch: Some(branch.to_string()),
            base_ref: tip_sha,
        })
    }

    /// Creates or reuses a nested temporary milestone worktree on
    /// `swarmoo/orch/<run_id>-ms-<milestone_id>` forked from `integration`.
    pub fn ensure_milestone_worktree(
        &self,
        integration: &WorktreeHandle,
        run_id: &str,
        milestone_id: &str,
    ) -> Result<WorktreeHandle, WorktreeError> {
        validate_segment("run_id", run_id)?;
        validate_segment("milestone_id", milestone_id)?;
        let slug = format!("orch-{run_id}-ms-{milestone_id}");
        let branch = orchestration_milestone_branch(run_id, milestone_id);
        self.create_child_worktree(integration, &slug, &branch)
    }

    /// Merges a child branch into an integration worktree, refusing to target `primary_repo`.
    pub fn merge_into_worktree(
        &self,
        integration_worktree: &Path,
        primary_repo: &Path,
        branch: &str,
        commit_msg: &str,
    ) -> Result<bool, WorktreeError> {
        if canonical_or_original(integration_worktree) == canonical_or_original(primary_repo) {
            return Err(WorktreeError::InvalidInput(
                "refusing to merge child branch directly into primary_repo".into(),
            ));
        }
        self.merge_branch(integration_worktree, branch, commit_msg)
    }

    /// Writes an idempotent empty Git checkpoint commit carrying a `Swarmoo-Checkpoint`
    /// trailer on a clean integration worktree (never `primary_repo`).
    /// If HEAD already carries an identical trailer, returns HEAD's SHA without committing.
    pub fn commit_checkpoint(
        &self,
        integration_worktree: &Path,
        primary_repo: &Path,
        checkpoint: &CheckpointTrailer,
        subject: &str,
    ) -> Result<String, WorktreeError> {
        if canonical_or_original(integration_worktree) == canonical_or_original(primary_repo) {
            return Err(WorktreeError::InvalidInput(
                "refusing to commit checkpoint directly onto primary_repo".into(),
            ));
        }
        validate_trailer_field("run_id", &checkpoint.run_id)?;
        validate_trailer_field("milestone_id", &checkpoint.milestone_id)?;
        validate_trailer_field("diff_digest", &checkpoint.diff_digest)?;

        if let Some((head_sha, existing)) = find_checkpoint_commit(
            integration_worktree,
            &checkpoint.run_id,
            &checkpoint.milestone_id,
            1,
        )? && existing == *checkpoint
        {
            return Ok(head_sha);
        }

        let status = run_git(
            Some(integration_worktree),
            &["status", "--porcelain", "--untracked-files=all"],
        )?;
        let dirty = String::from_utf8_lossy(&status.stdout);
        if !dirty.trim().is_empty() {
            return Err(WorktreeError::DirtyWorktree(dirty.trim().to_string()));
        }

        let trailer = format_checkpoint_trailer(checkpoint);
        let msg = format!("{}\n\n{trailer}\n", subject.trim());
        run_git(
            Some(integration_worktree),
            &[
                "-c",
                "user.name=Swarmoo",
                "-c",
                "user.email=swarmoo@local",
                "commit",
                "--allow-empty",
                "-m",
                &msg,
            ],
        )?;
        let head = run_git(Some(integration_worktree), &["rev-parse", "HEAD"])?;
        Ok(String::from_utf8_lossy(&head.stdout).trim().to_string())
    }

    /// Lands an orchestration branch locally using `KeepBranch` (default) or opt-in
    /// `FastForwardBase`. Dirty, detached, diverged, or conflicting base states
    /// automatically fall back to `LandingStatus::FallbackKeepBranch` without failing.
    pub fn land_branch(
        &self,
        primary_repo: &Path,
        branch: &str,
        policy: MergePolicy,
    ) -> Result<LandingStatus, WorktreeError> {
        let branch = branch.trim();
        if branch.is_empty() || !local_branch_exists(primary_repo, branch)? {
            return Err(WorktreeError::InvalidInput(format!(
                "branch not found: {branch}"
            )));
        }
        if policy == MergePolicy::KeepBranch {
            return Ok(LandingStatus::KeepBranch {
                branch: Some(branch.to_string()),
            });
        }

        let sym = safe_git_command(Some(primary_repo))
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .output()?;
        if !sym.status.success() {
            return Ok(LandingStatus::FallbackKeepBranch {
                branch: branch.to_string(),
                reason: "base repository HEAD is detached".into(),
            });
        }

        let status = run_git(
            Some(primary_repo),
            &["status", "--porcelain", "--untracked-files=all"],
        )?;
        if !String::from_utf8_lossy(&status.stdout).trim().is_empty() {
            return Ok(LandingStatus::FallbackKeepBranch {
                branch: branch.to_string(),
                reason: "base repository has uncommitted or untracked changes".into(),
            });
        }

        let base_head = String::from_utf8_lossy(
            &run_git(Some(primary_repo), &["rev-parse", "HEAD"])?.stdout,
        )
        .trim()
        .to_string();
        let orch_ref = format!("refs/heads/{branch}");
        let orch_head = String::from_utf8_lossy(
            &run_git(Some(primary_repo), &["rev-parse", "--verify", &orch_ref])?.stdout,
        )
        .trim()
        .to_string();

        let anc = safe_git_command(Some(primary_repo))
            .args(["merge-base", "--is-ancestor", &base_head, &orch_head])
            .output()?;
        match anc.status.code() {
            Some(0) => {}
            Some(1) => {
                return Ok(LandingStatus::FallbackKeepBranch {
                    branch: branch.to_string(),
                    reason: "base branch has diverged from orchestration branch".into(),
                });
            }
            _ => {
                let stderr = String::from_utf8_lossy(&anc.stderr).trim().to_string();
                return Err(WorktreeError::Git(if stderr.is_empty() {
                    format!("git merge-base --is-ancestor failed with {}", anc.status)
                } else {
                    stderr
                }));
            }
        }

        if let Err(WorktreeError::Git(msg)) =
            run_git(Some(primary_repo), &["merge", "--ff-only", branch])
        {
            return Ok(LandingStatus::FallbackKeepBranch {
                branch: branch.to_string(),
                reason: format!("fast-forward failed: {msg}"),
            });
        }
        let landed_commit_sha = String::from_utf8_lossy(
            &run_git(Some(primary_repo), &["rev-parse", "HEAD"])?.stdout,
        )
        .trim()
        .to_string();
        Ok(LandingStatus::FastForwarded {
            branch: branch.to_string(),
            landed_commit_sha,
        })
    }

    pub fn teardown(
        &self,
        primary_repo: &Path,
        worktree_path: &Path,
        force: bool,
    ) -> Result<(), WorktreeError> {
        if force && worktree_path.exists() {
            clear_readonly_tree(worktree_path)?;
        }

        let canonical =
            fs::canonicalize(worktree_path).unwrap_or_else(|_| worktree_path.to_path_buf());
        let path_str = canonical.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&path_str);

        match run_git(Some(primary_repo), &args) {
            Ok(_) => Ok(()),
            Err(WorktreeError::Git(msg)) if is_dirty_worktree_remove_error(&msg) => {
                Err(WorktreeError::DirtyWorktree(msg))
            }
            Err(WorktreeError::Git(msg)) if force && is_not_working_tree_remove_error(&msg) => {
                if worktree_list_contains_path(primary_repo, worktree_path)? {
                    return Err(WorktreeError::Git(msg));
                }
                if worktree_path.exists() {
                    if !leftover_worktree_matches_repo(primary_repo, worktree_path) {
                        return Err(WorktreeError::Git(msg));
                    }
                    fs::remove_dir_all(worktree_path)?;
                }
                let _ = self.prune(primary_repo);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
}

/// Build a non-interactive `git` command pinned to `LC_ALL=C` with safe config overrides.
pub fn safe_git_command(cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("LC_ALL", "C");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.args(SAFE_GIT_ARGS);
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    cmd
}

pub fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<Output, WorktreeError> {
    let output = safe_git_command(cwd).args(args).output()?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let msg = if stderr.is_empty() { stdout } else { stderr };
    Err(WorktreeError::Git(if msg.is_empty() {
        format!("git {} failed with status {}", args.join(" "), output.status)
    } else {
        msg
    }))
}

pub fn list_worktrees(repo_root: &Path) -> Result<Vec<ExistingWorktree>, WorktreeError> {
    let output = run_git(Some(repo_root), &["worktree", "list", "--porcelain"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_worktree_list_porcelain(&stdout))
}

pub fn parse_worktree_list_porcelain(output: &str) -> Vec<ExistingWorktree> {
    let mut entries = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch = None;
    let mut is_bare = false;
    let mut is_detached = false;
    let mut is_prunable = false;

    let flush = |entries: &mut Vec<ExistingWorktree>,
                 path: &mut Option<PathBuf>,
                 branch: &mut Option<String>,
                 is_bare: &mut bool,
                 is_detached: &mut bool,
                 is_prunable: &mut bool| {
        if let Some(p) = path.take() {
            entries.push(ExistingWorktree {
                path: p,
                branch: branch.take(),
                is_bare: *is_bare,
                is_detached: *is_detached,
                is_prunable: *is_prunable,
            });
        }
        *is_bare = false;
        *is_detached = false;
        *is_prunable = false;
    };

    for line in output.lines() {
        if line.trim().is_empty() {
            flush(
                &mut entries,
                &mut path,
                &mut branch,
                &mut is_bare,
                &mut is_detached,
                &mut is_prunable,
            );
            continue;
        }
        if let Some(value) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(value));
        } else if let Some(value) = line.strip_prefix("branch ") {
            branch = Some(
                value
                    .strip_prefix("refs/heads/")
                    .unwrap_or(value)
                    .to_string(),
            );
        } else if line == "detached" {
            is_detached = true;
        } else if line == "bare" {
            is_bare = true;
        } else if line.starts_with("prunable") {
            is_prunable = true;
        }
    }

    flush(
        &mut entries,
        &mut path,
        &mut branch,
        &mut is_bare,
        &mut is_detached,
        &mut is_prunable,
    );
    entries
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointTrailer {
    pub run_id: String,
    pub milestone_id: String,
    pub attempt: u32,
    pub diff_digest: String,
}

pub fn format_checkpoint_trailer(cp: &CheckpointTrailer) -> String {
    format!(
        "Swarmoo-Checkpoint: run={} milestone={} attempt={} digest={}",
        cp.run_id, cp.milestone_id, cp.attempt, cp.diff_digest
    )
}

pub fn parse_checkpoint_trailer(message: &str) -> Option<CheckpointTrailer> {
    for line in message.lines().rev() {
        let Some(rest) = line.trim().strip_prefix("Swarmoo-Checkpoint: ") else {
            continue;
        };
        let mut run_id = None;
        let mut milestone_id = None;
        let mut attempt = None;
        let mut diff_digest = None;
        for token in rest.split_whitespace() {
            let (k, v) = token.split_once('=')?;
            if v.is_empty() {
                return None;
            }
            match k {
                "run" => run_id = Some(v.to_string()),
                "milestone" => milestone_id = Some(v.to_string()),
                "attempt" => attempt = v.parse::<u32>().ok(),
                "digest" => diff_digest = Some(v.to_string()),
                _ => return None,
            }
        }
        return Some(CheckpointTrailer {
            run_id: run_id?,
            milestone_id: milestone_id?,
            attempt: attempt?,
            diff_digest: diff_digest?,
        });
    }
    None
}

/// Searches up to `limit` most recent commits for a `Swarmoo-Checkpoint` trailer
/// matching `(run_id, milestone_id)`, returning `(commit_sha, trailer)`.
pub fn find_checkpoint_commit(
    worktree_path: &Path,
    run_id: &str,
    milestone_id: &str,
    limit: usize,
) -> Result<Option<(String, CheckpointTrailer)>, WorktreeError> {
    if limit == 0 {
        return Ok(None);
    }
    let count_arg = format!("-n{limit}");
    let out = run_git(
        Some(worktree_path),
        &["log", &count_arg, "--format=%H%x1e%B%x1f"],
    )?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    for record in stdout.split('\x1f') {
        let trimmed = record.trim_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let Some((sha, body)) = trimmed.split_once('\x1e') else {
            continue;
        };
        if let Some(cp) = parse_checkpoint_trailer(body)
            && cp.run_id == run_id
            && cp.milestone_id == milestone_id
        {
            return Ok(Some((sha.trim().to_string(), cp)));
        }
    }
    Ok(None)
}

/// Computes a deterministic lowercase SHA-256 hex digest of tracked changes relative
/// to `audit_base_commit_sha` plus canonically sorted untracked non-ignored files
/// (symlinks are hashed by link target and never dereferenced).
pub fn compute_diff_digest(
    worktree_path: &Path,
    audit_base_commit_sha: &str,
) -> Result<String, WorktreeError> {
    let base_raw = audit_base_commit_sha.trim();
    if base_raw.is_empty() {
        return Err(WorktreeError::InvalidInput(
            "audit_base_commit_sha cannot be empty".into(),
        ));
    }
    let verify_spec = format!("{base_raw}^{{commit}}");
    let base_out = run_git(Some(worktree_path), &["rev-parse", "--verify", &verify_spec])?;
    let base_sha = String::from_utf8_lossy(&base_out.stdout).trim().to_string();

    let diff_out = run_git(
        Some(worktree_path),
        &[
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.noprefix=false",
            "diff",
            "--binary",
            "--no-ext-diff",
            "--no-color",
            "--no-renames",
            "--full-index",
            &base_sha,
        ],
    )?;

    let untracked_out = run_git(
        Some(worktree_path),
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let mut untracked: Vec<&[u8]> = untracked_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    untracked.sort();

    let mut hasher = Sha256::new();
    hasher.update(b"swarmoo-diff-digest-v1\0");
    hasher.update(&diff_out.stdout);
    hasher.update(b"\0UNTRACKED\0");

    for raw_rel in untracked {
        let rel_path = path_from_git_bytes(raw_rel);
        let full_path = worktree_path.join(&rel_path);
        let Ok(meta) = fs::symlink_metadata(&full_path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            hasher.update(b"symlink\0");
            hasher.update(raw_rel);
            hasher.update(b"\0");
            let target = fs::read_link(&full_path)?;
            hasher.update(target.to_string_lossy().as_bytes());
            hasher.update(b"\0");
        } else if meta.file_type().is_file() {
            let bytes = fs::read(&full_path)?;
            hasher.update(b"file\0");
            hasher.update(raw_rel);
            hasher.update(b"\0");
            hasher.update(&(bytes.len() as u64).to_be_bytes());
            hasher.update(b"\0");
            hasher.update(&bytes);
            hasher.update(b"\0");
        }
    }

    Ok(hasher.finish_hex())
}

fn validate_trailer_field(label: &str, value: &str) -> Result<(), WorktreeError> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(WorktreeError::InvalidInput(format!(
            "{label} must be non-empty and contain no whitespace"
        )));
    }
    Ok(())
}

fn path_from_git_bytes(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}

/// Minimal dependency-free FIPS 180-4 SHA-256 hasher (avoids adding `sha2` to `Cargo.toml`).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod sha256_tests {
    use super::Sha256;

    #[test]
    fn sha256_matches_fips_vectors() {
        let h_empty = Sha256::new();
        assert_eq!(
            h_empty.finish_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finish_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

pub fn orchestration_branch(run_id: &str) -> String {
    format!("swarmoo/orch/{run_id}")
}

pub fn orchestration_milestone_branch(run_id: &str, milestone_id: &str) -> String {
    format!("swarmoo/orch/{run_id}-ms-{milestone_id}")
}

pub fn branch_to_path_slug(branch: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;
    for ch in branch.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_was_dash = false;
        } else if !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "worktree".to_string()
    } else {
        trimmed
    }
}

pub fn generated_branch_slug(seed: u64) -> String {
    let adjectives = [
        "brave", "calm", "clear", "green", "lucky", "quiet", "rapid", "silver",
    ];
    let nouns = [
        "river", "cloud", "field", "forest", "harbor", "meadow", "stone", "valley",
    ];
    let adj = adjectives[(seed as usize) % adjectives.len()];
    let noun = nouns[((seed / adjectives.len() as u64) as usize) % nouns.len()];
    let suffix = seed & 0xffff;
    format!("worktree/{adj}-{noun}-{suffix:04x}")
}

pub fn worktree_changed_files(
    worktree_path: &Path,
    base_ref: Option<&str>,
) -> Result<Vec<String>, WorktreeError> {
    let mut changed = BTreeSet::new();

    let status_out = run_git(
        Some(worktree_path),
        &["status", "--porcelain", "--untracked-files=all"],
    )?;
    for path in parse_status_porcelain(&String::from_utf8_lossy(&status_out.stdout)) {
        changed.insert(path);
    }

    let diff_out = run_git(Some(worktree_path), &["diff", "--name-only"])?;
    for line in String::from_utf8_lossy(&diff_out.stdout).lines() {
        if !line.is_empty() {
            changed.insert(normalize_rel_path(&unquote_git_path(line)));
        }
    }

    let cached_out = run_git(Some(worktree_path), &["diff", "--cached", "--name-only"])?;
    for line in String::from_utf8_lossy(&cached_out.stdout).lines() {
        if !line.is_empty() {
            changed.insert(normalize_rel_path(&unquote_git_path(line)));
        }
    }

    if let Some(base) = base_ref {
        // Diff against the worktree's fork point (`merge-base(base, HEAD)`) so parallel
        // sibling tasks that advance `base` (e.g. `main`) do not appear as spurious deletions.
        let diff_base = run_git(Some(worktree_path), &["merge-base", base, "HEAD"])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| base.to_string());
        let base_out = run_git(Some(worktree_path), &["diff", "--name-only", &diff_base])?;
        for line in String::from_utf8_lossy(&base_out.stdout).lines() {
            if !line.is_empty() {
                changed.insert(normalize_rel_path(&unquote_git_path(line)));
            }
        }
    }

    Ok(changed.into_iter().collect())
}

fn parse_status_porcelain(output: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in output.lines() {
        if line.len() < 4 {
            continue;
        }
        let rest = &line[3..];
        if let Some((old, new)) = split_rename_entry(rest) {
            paths.push(normalize_rel_path(&unquote_git_path(old)));
            paths.push(normalize_rel_path(&unquote_git_path(new)));
        } else {
            paths.push(normalize_rel_path(&unquote_git_path(rest)));
        }
    }
    paths
}

fn split_rename_entry(rest: &str) -> Option<(&str, &str)> {
    rest.split_once(" -> ")
}

fn unquote_git_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if !(trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2) {
        return trimmed.to_string();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn normalize_rel_path(path: &str) -> String {
    path.replace('\\', "/")
}

fn local_branch_exists(repo_root: &Path, branch: &str) -> Result<bool, WorktreeError> {
    let ref_name = format!("refs/heads/{branch}");
    let output = safe_git_command(Some(repo_root))
        .args(["show-ref", "--verify", "--quiet", &ref_name])
        .output()?;
    if output.status.success() {
        return Ok(true);
    }
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(WorktreeError::Git(if stderr.is_empty() {
        format!("git show-ref failed with status {}", output.status)
    } else {
        stderr
    }))
}

pub(crate) fn is_dirty_worktree_remove_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    (lower.contains("contains modified or untracked files")
        && lower.contains("use --force to delete it"))
        || lower.contains("working trees containing submodules cannot be moved or removed")
}

pub(crate) fn is_not_working_tree_remove_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("is not a working tree") || lower.contains("is not a worktree")
}

fn worktree_list_contains_path(repo_root: &Path, path: &Path) -> Result<bool, WorktreeError> {
    let expected = canonical_or_original(path);
    Ok(list_worktrees(repo_root)?
        .into_iter()
        .any(|entry| canonical_or_original(&entry.path) == expected))
}

fn leftover_worktree_matches_repo(repo_root: &Path, path: &Path) -> bool {
    let git_file = path.join(".git");
    let Ok(content) = fs::read_to_string(&git_file) else {
        return false;
    };
    let Some(gitdir) = content.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let gitdir = PathBuf::from(gitdir.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        path.join(gitdir)
    };
    let Some(worktrees_dir) = git_common_worktrees_dir(repo_root) else {
        return false;
    };
    canonical_or_original(&gitdir).starts_with(canonical_or_original(&worktrees_dir))
}

fn git_common_worktrees_dir(repo_root: &Path) -> Option<PathBuf> {
    let output = run_git(Some(repo_root), &["rev-parse", "--git-common-dir"]).ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let common_dir = stdout.trim();
    if common_dir.is_empty() {
        return None;
    }
    let common_dir = PathBuf::from(common_dir);
    let common_dir = if common_dir.is_absolute() {
        common_dir
    } else {
        repo_root.join(common_dir)
    };
    Some(common_dir.join("worktrees"))
}

fn validate_segment(label: &str, value: &str) -> Result<(), WorktreeError> {
    if value.is_empty() {
        return Err(WorktreeError::InvalidInput(format!("{label} cannot be empty")));
    }
    let path = Path::new(value);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(WorktreeError::PathEscape {
            path: path.to_path_buf(),
            reason: format!("{label} must be a single normal path segment"),
        }),
    }
}

pub(crate) fn clear_readonly_tree(root: &Path) -> Result<(), WorktreeError> {
    if let Ok(meta) = fs::symlink_metadata(root) {
        if meta.file_type().is_symlink() {
            return Ok(());
        }
    }
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| WorktreeError::Io(e.into()))?;
        let ft = entry.file_type();
        if ft.is_symlink() {
            continue;
        }
        let mut perms = fs::symlink_metadata(entry.path())?.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = perms.mode() | if ft.is_dir() { 0o700 } else { 0o200 };
                perms.set_mode(mode);
            }
            #[cfg(not(unix))]
            {
                perms.set_readonly(false);
            }
            fs::set_permissions(entry.path(), perms)?;
        }
    }
    Ok(())
}

pub(crate) fn canonical_or_original(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut missing = Vec::new();
    let mut cur = path;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            missing.push(name.to_os_string());
        }
        if let Ok(mut canon) = fs::canonicalize(parent) {
            for part in missing.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cur = parent;
    }
    path.to_path_buf()
}
