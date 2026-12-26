use std::fs;
use std::path::Path;
use std::process::Command;

use swarmoo_core::SwarmooPaths;
use swarmoo_worktree::{
    WorkspaceConfig, WorktreeCreateOptions, WorktreeError, WorktreeManager, bootstrap_workspace,
    check_write_allowlist,
};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .env("LC_ALL", "C")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "Test User"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn parses_and_bootstraps_workspace_yaml_env_readonly_and_cache_links() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("swarmoo-home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);

    let yaml = r#"
env_files:
  - ".env.local"
  - ".env.missing"
readonly_mounts:
  - "config/dev.json"
cache_links:
  - "node_modules"
  - "target"
write_allowlist:
  - "src/**"
  - "tests/**"
"#;
    fs::write(repo.join("workspace.yaml"), yaml).unwrap();
    fs::write(repo.join(".env.local"), "APP_ENV=test\n").unwrap();
    fs::create_dir_all(repo.join("config")).unwrap();
    fs::write(repo.join("config/dev.json"), "{\"mode\":\"dev\"}\n").unwrap();
    fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    fs::write(repo.join("node_modules/pkg/index.js"), "module.exports = 1;\n").unwrap();
    fs::create_dir_all(repo.join("target/debug")).unwrap();
    fs::write(repo.join("target/debug/bin"), "cached").unwrap();

    let cfg = WorkspaceConfig::load_from_repo(&repo).unwrap().expect("workspace.yaml");
    assert_eq!(cfg.env_files, vec![".env.local", ".env.missing"]);
    assert_eq!(cfg.write_allowlist, vec!["src/**", "tests/**"]);

    let manager = WorktreeManager::new(home);
    let wt = manager
        .create(&WorktreeCreateOptions {
            project_id: "demo".into(),
            slug: "ws-boot".into(),
            primary_repo: repo.clone(),
            branch: None,
            base_ref: "HEAD".into(),
        })
        .unwrap();

    let report = bootstrap_workspace(&repo, &wt.path, &cfg).unwrap();
    assert_eq!(report.copied_env_files, vec![".env.local"]);
    assert_eq!(report.mounted_readonly, vec!["config/dev.json"]);
    assert_eq!(report.linked_caches, vec!["node_modules", "target"]);
    assert_eq!(report.skipped, vec![".env.missing"]);

    // env_files materialized with identical contents.
    assert_eq!(
        fs::read_to_string(wt.path.join(".env.local")).unwrap(),
        "APP_ENV=test\n"
    );

    // readonly_mounts are materialized with read-only permissions on disk.
    let ro_path = wt.path.join("config/dev.json");
    assert_eq!(
        fs::read_to_string(&ro_path).unwrap(),
        "{\"mode\":\"dev\"}\n"
    );
    assert!(fs::metadata(&ro_path).unwrap().permissions().readonly());

    // cache_links reuse host cache directories via symlink without copying.
    let nm_meta = fs::symlink_metadata(wt.path.join("node_modules")).unwrap();
    assert!(nm_meta.file_type().is_symlink());
    assert!(wt.path.join("node_modules/pkg/index.js").exists());
    let target_meta = fs::symlink_metadata(wt.path.join("target")).unwrap();
    assert!(target_meta.file_type().is_symlink());

    // Force teardown clears readonly_mounts cleanly.
    manager.teardown(&repo, &wt.path, true).unwrap();
    assert!(!wt.path.exists());
}

#[test]
fn bootstrap_rejects_path_escape_in_workspace_yaml() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("primary");
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&wt).unwrap();

    let cfg = WorkspaceConfig::from_yaml_str("env_files: ['../secret.env']\n").unwrap();
    let err = bootstrap_workspace(&repo, &wt, &cfg).unwrap_err();
    assert!(matches!(err, WorktreeError::PathEscape { .. }));
}

#[test]
fn write_allowlist_checks_status_diff_and_untracked_files() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("swarmoo-home"));
    let repo = tmp.path().join("primary");
    init_repo(&repo);
    let manager = WorktreeManager::new(home);
    let wt = manager
        .create(&WorktreeCreateOptions {
            project_id: "demo".into(),
            slug: "allow".into(),
            primary_repo: repo.clone(),
            branch: None,
            base_ref: "HEAD".into(),
        })
        .unwrap();

    let allow = vec!["src/**".to_string(), "tests/**".to_string()];

    // Clean worktree passes.
    assert!(check_write_allowlist(&wt.path, &allow, None).unwrap().is_ok());

    // In-allowlist modification + untracked file passes.
    fs::write(wt.path.join("src/lib.rs"), "pub fn ok() -> u8 { 1 }\n").unwrap();
    fs::create_dir_all(wt.path.join("tests")).unwrap();
    fs::write(wt.path.join("tests/basic.rs"), "#[test] fn t() {}\n").unwrap();
    assert!(check_write_allowlist(&wt.path, &allow, None).unwrap().is_ok());

    // Out-of-allowlist modified tracked file fails.
    fs::write(wt.path.join("Cargo.toml"), "[package]\nname = \"hacked\"\n").unwrap();
    let report = check_write_allowlist(&wt.path, &allow, None).unwrap();
    assert!(!report.is_ok());
    assert_eq!(report.violations, vec!["Cargo.toml"]);

    // Restore Cargo.toml, then add nested untracked file outside allowlist.
    git(&wt.path, &["checkout", "--", "Cargo.toml"]);
    fs::create_dir_all(wt.path.join("secrets")).unwrap();
    fs::write(wt.path.join("secrets/token.txt"), "nope").unwrap();
    let report = check_write_allowlist(&wt.path, &allow, None).unwrap();
    assert_eq!(report.violations, vec!["secrets/token.txt"]);

    // Remove untracked file, commit out-of-allowlist change, verify base_ref check catches it.
    fs::remove_dir_all(wt.path.join("secrets")).unwrap();
    fs::write(wt.path.join("Cargo.toml"), "[package]\nname = \"committed\"\n").unwrap();
    git(&wt.path, &["add", "Cargo.toml"]);
    git(&wt.path, &["commit", "-m", "sneaky"]);
    let report = check_write_allowlist(&wt.path, &allow, Some("main")).unwrap();
    assert!(report.violations.contains(&"Cargo.toml".to_string()));
}
