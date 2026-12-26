use std::io;
use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid path '{path}': {reason}")]
    PathEscape { path: PathBuf, reason: String },
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("git command failed: {0}")]
    Git(String),
    #[error("worktree contains modified or untracked files: {0}")]
    DirtyWorktree(String),
    #[error("git merge conflict: {0}")]
    MergeConflict(String),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("glob pattern error: {0}")]
    Glob(#[from] globset::Error),
}
