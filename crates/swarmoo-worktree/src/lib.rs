pub mod error;
pub mod git;
pub mod policy;
pub mod shim;
pub mod workspace;

pub use error::WorktreeError;
pub use git::{
    ExistingWorktree, SAFE_GIT_ARGS, WorktreeCreateOptions, WorktreeHandle, WorktreeManager,
    branch_to_path_slug, generated_branch_slug, list_worktrees, parse_worktree_list_porcelain,
    run_git, safe_git_command, worktree_changed_files,
};
pub use policy::{CommandContext, CommandVerdict, PolicyMode, evaluate_command};
pub use shim::{
    DEFAULT_SHIM_TOOLS, ShimEnv, build_shim_env, format_unix_shim, format_windows_shim,
    generate_shims, resolve_real_program, strip_shim_dir_from_path,
};
pub use workspace::{
    AllowlistReport, BootstrapReport, WORKSPACE_YAML_FILE, WorkspaceConfig, bootstrap_workspace,
    check_write_allowlist,
};
