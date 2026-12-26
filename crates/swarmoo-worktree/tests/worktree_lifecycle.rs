use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use swarmoo_core::SwarmooPaths;
use swarmoo_worktree::{
    WorktreeCreateOptions, WorktreeError, WorktreeManager,
};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git -C {} {} failed: {}",
        repo.display(),
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "Test User"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn create_reuses_branch_keeps_primary_clean_and_teardown_recovers_stale() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("swarmoo-home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);

    let primary_head = git(&repo, &["rev-parse", "HEAD"]);
    let manager = WorktreeManager::new(home.clone());

    let handle = manager
        .create(&WorktreeCreateOptions {
            project_id: "proj-a".into(),
            slug: "task-1".into(),
            primary_repo: repo.clone(),
            branch: Some("worker/task-1".into()),
            base_ref: "HEAD".into(),
        })
        .unwrap();

    assert_eq!(handle.path, home.worktree_dir("proj-a", "task-1"));
    assert_eq!(handle.branch, "worker/task-1");
    assert!(handle.path.join("README.md").exists());

    // Edit and commit inside worker worktree; primary repo must stay untouched.
    fs::write(handle.path.join("worker.txt"), "isolated\n").unwrap();
    git(&handle.path, &["add", "worker.txt"]);
    git(&handle.path, &["commit", "-m", "worker change"]);

    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), primary_head);
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(!repo.join("worker.txt").exists());

    // Dirty teardown without force is rejected as DirtyWorktree.
    fs::write(handle.path.join("dirty.txt"), "untracked\n").unwrap();
    let err = manager.teardown(&repo, &handle.path, false).unwrap_err();
    assert!(
        matches!(err, WorktreeError::DirtyWorktree(_)),
        "expected DirtyWorktree, got {err:?}"
    );

    // Force teardown removes worktree cleanly while preserving branch commits.
    manager.teardown(&repo, &handle.path, true).unwrap();
    assert!(!handle.path.exists());

    // Recreating with the same branch reuses the existing branch and its commit.
    let reused = manager
        .create(&WorktreeCreateOptions {
            project_id: "proj-a".into(),
            slug: "task-1".into(),
            primary_repo: repo.clone(),
            branch: Some("worker/task-1".into()),
            base_ref: "HEAD".into(),
        })
        .unwrap();
    assert!(reused.path.join("worker.txt").exists());

    let listed = manager.list(&repo).unwrap();
    assert!(listed.iter().any(|w| w.branch.as_deref() == Some("worker/task-1")));

    // Simulate stale leftover directory after metadata removal; force teardown recovers it.
    let gitdir_file = reused.path.join(".git");
    let saved_git_file = fs::read_to_string(&gitdir_file).unwrap();
    manager.teardown(&repo, &reused.path, true).unwrap();
    fs::create_dir_all(&reused.path).unwrap();
    fs::write(reused.path.join(".git"), saved_git_file).unwrap();

    manager.teardown(&repo, &reused.path, true).unwrap();
    assert!(!reused.path.exists());

    // Verify worktree list only has primary repo left.
    let remaining: Vec<PathBuf> = manager.list(&repo).unwrap().into_iter().map(|w| w.path).collect();
    assert_eq!(remaining.len(), 1);
}

#[test]
fn rejects_escaping_project_id_and_slug() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("swarmoo-home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);
    let manager = WorktreeManager::new(home);

    let err = manager
        .create(&WorktreeCreateOptions {
            project_id: "../escape".into(),
            slug: "task-1".into(),
            primary_repo: repo.clone(),
            branch: None,
            base_ref: "HEAD".into(),
        })
        .unwrap_err();
    assert!(matches!(err, WorktreeError::PathEscape { .. }));

    let err = manager
        .create(&WorktreeCreateOptions {
            project_id: "proj-a".into(),
            slug: "a/b".into(),
            primary_repo: repo,
            branch: None,
            base_ref: "HEAD".into(),
        })
        .unwrap_err();
    assert!(matches!(err, WorktreeError::PathEscape { .. }));
}

#[test]
fn safe_git_command_neutralizes_malicious_pre_commit_hook() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    let marker = tmp.path().join("hook-ran.txt");
    let hook_path = repo.join(".git").join("hooks").join("pre-commit");
    fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\necho pwned > '{}'\nexit 1\n",
        marker.display()
    );
    fs::write(&hook_path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Confirm safe run_git bypasses the malicious hook and succeeds.
    fs::write(repo.join("safe.txt"), "ok\n").unwrap();
    swarmoo_worktree::run_git(Some(&repo), &["add", "safe.txt"]).unwrap();
    swarmoo_worktree::run_git(
        Some(&repo),
        &[
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "user.name=Test User",
            "commit",
            "-m",
            "safe commit",
        ],
    )
    .unwrap();
    assert!(!marker.exists(), "malicious pre-commit hook must not run");

    // Sanity check: unguarded git DOES execute the hook (proves test isn't vacuous).
    fs::write(repo.join("unguarded.txt"), "boom\n").unwrap();
    git(&repo, &["add", "unguarded.txt"]);
    let status = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["commit", "-m", "should trigger hook"])
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(marker.exists());
}
