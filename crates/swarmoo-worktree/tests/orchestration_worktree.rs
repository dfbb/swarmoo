use std::fs;
use std::path::Path;
use std::process::Command;

use swarmoo_core::{LandingStatus, MergePolicy, SwarmooPaths};
use swarmoo_worktree::{
    CheckpointTrailer, WorktreeError, WorktreeManager, compute_diff_digest,
    find_checkpoint_commit, format_checkpoint_trailer, orchestration_branch,
    orchestration_milestone_branch, parse_checkpoint_trailer, resolve_contained_path,
};
use tempfile::TempDir;

#[allow(dead_code)]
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

#[allow(dead_code)]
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
fn resolve_contained_path_allows_in_tree_and_rejects_traversal_and_symlinks() {
    let tmp = TempDir::new().unwrap();
    let wt = tmp.path().join("wt");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(wt.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(wt.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(outside.join("secret.txt"), "nope\n").unwrap();

    let resolved = resolve_contained_path(&wt, "src/lib.rs").unwrap();
    assert_eq!(resolved, fs::canonicalize(wt.join("src/lib.rs")).unwrap());

    // Non-existent nested file under a safe directory still resolves cleanly.
    let future = resolve_contained_path(&wt, "src/new_file.rs").unwrap();
    assert!(future.starts_with(fs::canonicalize(&wt).unwrap()));

    for bad in ["", ".", "..", "../outside/secret.txt", "src/../../outside/secret.txt", "~/secret"] {
        assert!(
            matches!(resolve_contained_path(&wt, bad), Err(WorktreeError::PathEscape { .. })),
            "expected PathEscape for {bad:?}"
        );
    }
    let abs = outside.join("secret.txt");
    assert!(matches!(
        resolve_contained_path(&wt, abs.to_str().unwrap()),
        Err(WorktreeError::PathEscape { .. })
    ));

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, wt.join("dir-escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), wt.join("file-escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("missing.txt"), wt.join("dangling-escape")).unwrap();
        std::os::unix::fs::symlink(wt.join("src/lib.rs"), wt.join("safe-link")).unwrap();
        // Self-referencing symlink loop must reject cleanly instead of hanging.
        std::os::unix::fs::symlink(wt.join("loop-a"), wt.join("loop-b")).unwrap();
        std::os::unix::fs::symlink(wt.join("loop-b"), wt.join("loop-a")).unwrap();

        for escaped in ["dir-escape/secret.txt", "dir-escape/new.txt", "file-escape", "dangling-escape", "loop-a"] {
            assert!(
                matches!(resolve_contained_path(&wt, escaped), Err(WorktreeError::PathEscape { .. })),
                "expected PathEscape for symlink {escaped:?}"
            );
        }
        assert_eq!(
            resolve_contained_path(&wt, "safe-link").unwrap(),
            fs::canonicalize(wt.join("src/lib.rs")).unwrap()
        );
    }
}

#[test]
fn orchestration_integration_and_milestone_worktrees_isolate_primary_repo() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);
    let primary_head = git(&repo, &["rev-parse", "HEAD"]);
    let mgr = WorktreeManager::new(home.clone());

    assert_eq!(orchestration_branch("run-1"), "swarmoo/orch/run-1");
    assert_eq!(
        orchestration_milestone_branch("run-1", "ms-1"),
        "swarmoo/orch/run-1-ms-ms-1"
    );

    let integration = mgr
        .ensure_orchestration_worktree("proj-a", "run-1", &repo, "HEAD")
        .unwrap();
    assert_eq!(integration.path, home.worktree_dir("proj-a", "orch-run-1"));
    assert_eq!(integration.branch, "swarmoo/orch/run-1");

    // Reuse returns the same persistent integration worktree.
    let reused = mgr
        .ensure_orchestration_worktree("proj-a", "run-1", &repo, "HEAD")
        .unwrap();
    assert_eq!(reused.path, integration.path);
    assert_eq!(reused.branch, integration.branch);

    // Advance integration worktree before forking milestone worktree.
    fs::write(integration.path.join("base.txt"), "from integration\n").unwrap();
    git(&integration.path, &["add", "base.txt"]);
    git(&integration.path, &["commit", "-m", "integration commit"]);
    let int_tip = git(&integration.path, &["rev-parse", "HEAD"]);

    // Temporary milestone worktree forks from integration tip, not primary HEAD.
    let ms = mgr
        .ensure_milestone_worktree(&integration, "run-1", "ms-1")
        .unwrap();
    assert_eq!(ms.branch, "swarmoo/orch/run-1-ms-ms-1");
    assert_eq!(ms.path, home.worktree_dir("proj-a", "orch-run-1-ms-ms-1"));
    assert_eq!(git(&ms.path, &["merge-base", "HEAD", &int_tip]), int_tip);
    assert!(ms.path.join("base.txt").exists());

    fs::write(ms.path.join("ms1.txt"), "milestone work\n").unwrap();
    git(&ms.path, &["add", "ms1.txt"]);
    git(&ms.path, &["commit", "-m", "ms-1 work"]);

    // Refuses merging child branch directly into primary_repo.
    let err = mgr
        .merge_into_worktree(&repo, &repo, &ms.branch, "forbidden")
        .unwrap_err();
    assert!(matches!(err, WorktreeError::InvalidInput(_)), "got {err:?}");

    // Merges cleanly into integration worktree while primary_repo stays untouched.
    let merged = mgr
        .merge_into_worktree(&integration.path, &repo, &ms.branch, "Merge ms-1")
        .unwrap();
    assert!(merged);
    assert!(integration.path.join("ms1.txt").exists());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), primary_head);
    assert!(!repo.join("base.txt").exists());
    assert!(!repo.join("ms1.txt").exists());

    // Generic child branch helper works from updated integration tip too.
    let child = mgr
        .create_child_worktree(&integration, "orch-run-1-cand-a", "swarmoo/orch/run-1-cand-a")
        .unwrap();
    assert!(child.path.join("ms1.txt").exists());

    // Rejects path-escaping run_id / milestone_id.
    assert!(matches!(
        mgr.ensure_orchestration_worktree("proj-a", "../bad", &repo, "HEAD"),
        Err(WorktreeError::PathEscape { .. })
    ));
    assert!(matches!(
        mgr.ensure_milestone_worktree(&integration, "run-1", "a/b"),
        Err(WorktreeError::PathEscape { .. })
    ));

    mgr.teardown(&repo, &child.path, true).unwrap();
    mgr.teardown(&repo, &ms.path, true).unwrap();
    mgr.teardown(&repo, &integration.path, true).unwrap();
}

#[test]
fn diff_digest_is_deterministic_and_checkpoint_commits_are_idempotent() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);
    let mgr = WorktreeManager::new(home);
    let integration = mgr
        .ensure_orchestration_worktree("proj-a", "run-cp", &repo, "HEAD")
        .unwrap();
    let base_sha = git(&integration.path, &["rev-parse", "HEAD"]);

    let clean_digest = compute_diff_digest(&integration.path, &base_sha).unwrap();
    assert_eq!(clean_digest.len(), 64);
    assert!(clean_digest.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(clean_digest, compute_diff_digest(&integration.path, &base_sha).unwrap());

    // Tracked edit yields identical digest when unstaged, staged, and committed.
    fs::write(integration.path.join("README.md"), "hello world\n").unwrap();
    let d_unstaged = compute_diff_digest(&integration.path, &base_sha).unwrap();
    assert_ne!(d_unstaged, clean_digest);
    git(&integration.path, &["add", "README.md"]);
    let d_staged = compute_diff_digest(&integration.path, &base_sha).unwrap();
    assert_eq!(d_unstaged, d_staged);
    git(&integration.path, &["commit", "-m", "update readme"]);
    let d_committed = compute_diff_digest(&integration.path, &base_sha).unwrap();
    assert_eq!(d_staged, d_committed);

    // Untracked file changes digest; symlink outside worktree is NOT dereferenced.
    fs::write(integration.path.join("new.txt"), "alpha\n").unwrap();
    let d_untracked = compute_diff_digest(&integration.path, &base_sha).unwrap();
    assert_ne!(d_untracked, d_committed);
    #[cfg(unix)]
    {
        let secret = tmp.path().join("outside-secret.txt");
        fs::write(&secret, "v1").unwrap();
        std::os::unix::fs::symlink(&secret, integration.path.join("ext-link")).unwrap();
        let d_link_v1 = compute_diff_digest(&integration.path, &base_sha).unwrap();
        assert_ne!(d_link_v1, d_untracked);
        fs::write(&secret, "v2-totally-different").unwrap();
        let d_link_v2 = compute_diff_digest(&integration.path, &base_sha).unwrap();
        assert_eq!(d_link_v1, d_link_v2, "diff_digest must not read outside symlink target");
        fs::remove_file(integration.path.join("ext-link")).unwrap();
    }

    // Dirty integration worktree refuses checkpoint commit.
    let cp = CheckpointTrailer {
        run_id: "run-cp".into(),
        milestone_id: "ms-1".into(),
        attempt: 2,
        diff_digest: d_committed.clone(),
    };
    let trailer_line = format_checkpoint_trailer(&cp);
    assert_eq!(
        trailer_line,
        format!("Swarmoo-Checkpoint: run=run-cp milestone=ms-1 attempt=2 digest={d_committed}")
    );
    assert_eq!(parse_checkpoint_trailer(&format!("subj\n\n{trailer_line}\n")), Some(cp.clone()));
    assert_eq!(parse_checkpoint_trailer("Swarmoo-Checkpoint: run=r milestone=m attempt=bad digest=abc"), None);
    assert!(matches!(
        mgr.commit_checkpoint(&integration.path, &repo, &cp, "checkpoint ms-1"),
        Err(WorktreeError::DirtyWorktree(_))
    ));
    fs::remove_file(integration.path.join("new.txt")).unwrap();

    // Refuses committing checkpoints directly on primary_repo.
    assert!(matches!(
        mgr.commit_checkpoint(&repo, &repo, &cp, "checkpoint ms-1"),
        Err(WorktreeError::InvalidInput(_))
    ));

    // Clean checkpoint commit succeeds, preserves diff_digest, and is idempotent.
    let cp_sha = mgr
        .commit_checkpoint(&integration.path, &repo, &cp, "checkpoint ms-1")
        .unwrap();
    assert_eq!(compute_diff_digest(&integration.path, &base_sha).unwrap(), d_committed);
    let head_count_1: usize = git(&integration.path, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    let cp_sha_again = mgr
        .commit_checkpoint(&integration.path, &repo, &cp, "checkpoint ms-1")
        .unwrap();
    let head_count_2: usize = git(&integration.path, &["rev-list", "--count", "HEAD"]).parse().unwrap();
    assert_eq!(cp_sha, cp_sha_again);
    assert_eq!(head_count_1, head_count_2);

    // Reconciliation lookup finds trailer at HEAD and across recent commits.
    assert_eq!(
        find_checkpoint_commit(&integration.path, "run-cp", "ms-1", 1).unwrap(),
        Some((cp_sha.clone(), cp.clone()))
    );
    assert_eq!(
        find_checkpoint_commit(&integration.path, "run-cp", "ms-1", 0).unwrap(),
        None
    );
    fs::write(integration.path.join("after.txt"), "later\n").unwrap();
    git(&integration.path, &["add", "after.txt"]);
    git(&integration.path, &["commit", "-m", "after checkpoint"]);
    assert_eq!(
        find_checkpoint_commit(&integration.path, "run-cp", "ms-1", 1).unwrap(),
        None
    );
    assert_eq!(
        find_checkpoint_commit(&integration.path, "run-cp", "ms-1", 5).unwrap(),
        Some((cp_sha, cp))
    );

    mgr.teardown(&repo, &integration.path, true).unwrap();
}

#[test]
fn land_branch_handles_keep_branch_fast_forward_and_dirty_or_diverged_fallback() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);
    let initial_head = git(&repo, &["rev-parse", "HEAD"]);
    let mgr = WorktreeManager::new(home);

    let wt = mgr
        .ensure_orchestration_worktree("proj-land", "run-l1", &repo, "HEAD")
        .unwrap();
    fs::write(wt.path.join("landed.txt"), "ok\n").unwrap();
    git(&wt.path, &["add", "landed.txt"]);
    git(&wt.path, &["commit", "-m", "orch commit"]);
    let orch_head = git(&wt.path, &["rev-parse", "HEAD"]);

    // 1. Default keep_branch leaves primary repo untouched.
    let kept = mgr
        .land_branch(&repo, &wt.branch, MergePolicy::KeepBranch)
        .unwrap();
    assert_eq!(
        kept,
        LandingStatus::KeepBranch {
            branch: Some(wt.branch.clone())
        }
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), initial_head);

    // 2. Dirty base repo with fast_forward_base falls back safely to keep_branch.
    fs::write(repo.join("untracked.txt"), "dirty\n").unwrap();
    let dirty = mgr
        .land_branch(&repo, &wt.branch, MergePolicy::FastForwardBase)
        .unwrap();
    assert!(
        matches!(&dirty, LandingStatus::FallbackKeepBranch { branch, reason }
            if *branch == wt.branch && reason.contains("uncommitted")),
        "expected dirty fallback, got {dirty:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), initial_head);
    fs::remove_file(repo.join("untracked.txt")).unwrap();

    // 3. Clean ancestor base repo fast-forwards cleanly.
    let ff = mgr
        .land_branch(&repo, &wt.branch, MergePolicy::FastForwardBase)
        .unwrap();
    assert_eq!(
        ff,
        LandingStatus::FastForwarded {
            branch: wt.branch.clone(),
            landed_commit_sha: orch_head.clone(),
        }
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), orch_head);
    assert!(repo.join("landed.txt").exists());
    mgr.teardown(&repo, &wt.path, true).unwrap();

    // 4. Diverged base repo falls back safely to keep_branch.
    let wt2 = mgr
        .ensure_orchestration_worktree("proj-land", "run-l2", &repo, "HEAD")
        .unwrap();
    fs::write(wt2.path.join("orch2.txt"), "orch2\n").unwrap();
    git(&wt2.path, &["add", "orch2.txt"]);
    git(&wt2.path, &["commit", "-m", "orch2 commit"]);

    fs::write(repo.join("main-ahead.txt"), "diverge\n").unwrap();
    git(&repo, &["add", "main-ahead.txt"]);
    git(&repo, &["commit", "-m", "main diverged"]);
    let diverged_head = git(&repo, &["rev-parse", "HEAD"]);

    let diverged = mgr
        .land_branch(&repo, &wt2.branch, MergePolicy::FastForwardBase)
        .unwrap();
    assert!(
        matches!(&diverged, LandingStatus::FallbackKeepBranch { branch, reason }
            if *branch == wt2.branch && reason.contains("diverged")),
        "expected diverged fallback, got {diverged:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), diverged_head);
    assert!(!repo.join("orch2.txt").exists());

    // 5. Detached HEAD falls back safely to keep_branch.
    git(&repo, &["checkout", "--detach", &orch_head]);
    let detached = mgr
        .land_branch(&repo, &wt2.branch, MergePolicy::FastForwardBase)
        .unwrap();
    assert!(
        matches!(&detached, LandingStatus::FallbackKeepBranch { branch, reason }
            if *branch == wt2.branch && reason.contains("detached")),
        "expected detached fallback, got {detached:?}"
    );

    // 6. Missing branch returns InvalidInput.
    assert!(matches!(
        mgr.land_branch(&repo, "swarmoo/orch/does-not-exist", MergePolicy::KeepBranch),
        Err(WorktreeError::InvalidInput(_))
    ));

    mgr.teardown(&repo, &wt2.path, true).unwrap();
}
