use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use swarmoo_core::SwarmooPaths;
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
