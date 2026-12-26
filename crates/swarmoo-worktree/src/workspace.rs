use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::error::WorktreeError;
use crate::git::worktree_changed_files;

pub const WORKSPACE_YAML_FILE: &str = "workspace.yaml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    pub env_files: Vec<String>,
    pub readonly_mounts: Vec<String>,
    pub cache_links: Vec<String>,
    pub write_allowlist: Vec<String>,
}

impl WorkspaceConfig {
    pub fn from_yaml_str(raw: &str) -> Result<Self, WorktreeError> {
        Ok(serde_yaml::from_str(raw)?)
    }

    pub fn load_from_repo(repo_root: &Path) -> Result<Option<Self>, WorktreeError> {
        let path = repo_root.join(WORKSPACE_YAML_FILE);
        match fs::read_to_string(&path) {
            Ok(raw) => Ok(Some(Self::from_yaml_str(&raw)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(WorktreeError::Io(err)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.env_files.is_empty()
            && self.readonly_mounts.is_empty()
            && self.cache_links.is_empty()
            && self.write_allowlist.is_empty()
    }

    pub fn save_to_repo(&self, repo_root: &Path) -> Result<PathBuf, WorktreeError> {
        let path = repo_root.join(WORKSPACE_YAML_FILE);
        let yaml = serde_yaml::to_string(self)?;
        fs::write(&path, yaml)?;
        Ok(path)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootstrapReport {
    pub copied_env_files: Vec<String>,
    pub mounted_readonly: Vec<String>,
    pub linked_caches: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowlistReport {
    pub changed_paths: Vec<String>,
    pub violations: Vec<String>,
}

impl AllowlistReport {
    pub fn is_ok(&self) -> bool {
        self.violations.is_empty()
    }
}

pub fn bootstrap_workspace(
    primary_repo: &Path,
    worktree_path: &Path,
    config: &WorkspaceConfig,
) -> Result<BootstrapReport, WorktreeError> {
    let mut report = BootstrapReport::default();

    for rel in &config.env_files {
        let (src, dst) = resolve_pair(primary_repo, worktree_path, rel)?;
        if !src.exists() {
            report.skipped.push(rel.clone());
            continue;
        }
        copy_entry(&src, &dst)?;
        report.copied_env_files.push(rel.clone());
    }

    for rel in &config.readonly_mounts {
        let (src, dst) = resolve_pair(primary_repo, worktree_path, rel)?;
        if src.exists() {
            copy_entry(&src, &dst)?;
        }
        if dst.exists() {
            set_readonly_tree(&dst)?;
            report.mounted_readonly.push(rel.clone());
        } else {
            report.skipped.push(rel.clone());
        }
    }

    for rel in &config.cache_links {
        let (src, dst) = resolve_pair(primary_repo, worktree_path, rel)?;
        if !src.exists() {
            report.skipped.push(rel.clone());
            continue;
        }
        if fs::symlink_metadata(&dst).is_ok() {
            report.linked_caches.push(rel.clone());
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        create_symlink(&src, &dst)?;
        report.linked_caches.push(rel.clone());
    }

    Ok(report)
}

pub fn check_write_allowlist(
    worktree_path: &Path,
    allowlist: &[String],
    base_ref: Option<&str>,
) -> Result<AllowlistReport, WorktreeError> {
    let changed_paths = worktree_changed_files(worktree_path, base_ref)?;
    if allowlist.is_empty() {
        return Ok(AllowlistReport {
            changed_paths,
            violations: Vec::new(),
        });
    }

    let mut builder = GlobSetBuilder::new();
    for pattern in allowlist {
        builder.add(Glob::new(pattern)?);
    }
    let set = builder.build()?;

    let violations = changed_paths
        .iter()
        .filter(|path| !set.is_match(path.as_str()))
        .cloned()
        .collect();

    Ok(AllowlistReport {
        changed_paths,
        violations,
    })
}

fn resolve_pair(
    primary_repo: &Path,
    worktree_path: &Path,
    rel: &str,
) -> Result<(PathBuf, PathBuf), WorktreeError> {
    let rel_path = Path::new(rel);
    if rel.trim().is_empty() {
        return Err(WorktreeError::InvalidInput(
            "workspace.yaml entry path cannot be empty".into(),
        ));
    }
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(WorktreeError::PathEscape {
                    path: rel_path.to_path_buf(),
                    reason: "workspace.yaml paths must be relative and stay within repository"
                        .into(),
                });
            }
        }
    }
    Ok((primary_repo.join(rel_path), worktree_path.join(rel_path)))
}

fn copy_entry(src: &Path, dst: &Path) -> Result<(), WorktreeError> {
    if src.is_dir() {
        for entry in WalkDir::new(src).follow_links(false) {
            let entry = entry.map_err(|e| WorktreeError::Io(e.into()))?;
            let rel = entry
                .path()
                .strip_prefix(src)
                .map_err(|e| WorktreeError::InvalidInput(e.to_string()))?;
            let target = dst.join(rel);
            if entry.file_type().is_dir() {
                fs::create_dir_all(&target)?;
            } else {
                copy_file(entry.path(), &target)?;
            }
        }
        Ok(())
    } else {
        copy_file(src, dst)
    }
}

fn copy_file(src: &Path, dst: &Path) -> Result<(), WorktreeError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if dst.exists() {
        let mut perms = fs::metadata(dst)?.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            #[cfg(not(unix))]
            {
                perms.set_readonly(false);
            }
            fs::set_permissions(dst, perms)?;
        }
    }
    fs::copy(src, dst)?;
    Ok(())
}

fn set_readonly_tree(path: &Path) -> Result<(), WorktreeError> {
    if path.is_file() {
        set_readonly(path)?;
        return Ok(());
    }
    let mut dirs = Vec::new();
    for entry in WalkDir::new(path).follow_links(false) {
        let entry = entry.map_err(|e| WorktreeError::Io(e.into()))?;
        let ft = entry.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            dirs.push(entry.path().to_path_buf());
        } else {
            set_readonly(entry.path())?;
        }
    }
    for dir in dirs.into_iter().rev() {
        set_readonly(&dir)?;
    }
    Ok(())
}

fn set_readonly(path: &Path) -> Result<(), WorktreeError> {
    let mut perms = fs::symlink_metadata(path)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(unix)]
fn create_symlink(src: &Path, dst: &Path) -> Result<(), WorktreeError> {
    std::os::unix::fs::symlink(src, dst)?;
    Ok(())
}

#[cfg(windows)]
fn create_symlink(src: &Path, dst: &Path) -> Result<(), WorktreeError> {
    if src.is_dir() {
        std::os::windows::fs::symlink_dir(src, dst)?;
    } else {
        std::os::windows::fs::symlink_file(src, dst)?;
    }
    Ok(())
}
