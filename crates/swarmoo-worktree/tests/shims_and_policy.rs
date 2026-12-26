use std::env;
use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use swarmoo_core::{SafetyMode, SwarmooPaths};
use swarmoo_worktree::{
    CommandContext, CommandVerdict, DEFAULT_SHIM_TOOLS, PolicyMode, SAFE_GIT_ARGS, build_shim_env,
    evaluate_command, format_unix_shim, format_windows_shim, generate_shims, resolve_real_program,
    strip_shim_dir_from_path,
};
use tempfile::TempDir;

#[test]
fn formats_unix_and_windows_shim_wrappers() {
    let unix = format_unix_shim(Path::new("/opt/swarmoo bin/swarmoo's"), "git");
    assert!(unix.starts_with("#!/bin/sh\n"));
    assert!(unix.contains("__shim 'git' \"$@\""));
    assert!(unix.contains("'/opt/swarmoo bin/swarmoo'\\''s'"));

    let win = format_windows_shim(Path::new(r"C:\Program Files\Swarmoo\swarmoo.exe"), "git");
    assert!(win.starts_with("@echo off\r\n"));
    assert!(win.contains(r#""C:\Program Files\Swarmoo\swarmoo.exe" __shim git %*"#));
}

#[cfg(unix)]
#[test]
fn generates_executable_shims_and_executes_delegation_without_recursion() {
    let tmp = TempDir::new().unwrap();
    let home = SwarmooPaths::from_home(tmp.path().join("home"));
    let shim_dir = home.shim_dir("bot-1");
    let fake_bin_dir = tmp.path().join("real-bin");
    fs::create_dir_all(&fake_bin_dir).unwrap();

    // Fake swarmoo binary echoing its argv and SWARMOO_REAL_PATH.
    let fake_swarmoo = tmp.path().join("swarmoo-stub");
    fs::write(
        &fake_swarmoo,
        "#!/bin/sh\nprintf 'ARGS=%s\\nREAL=%s\\n' \"$*\" \"$SWARMOO_REAL_PATH\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake_swarmoo, fs::Permissions::from_mode(0o755)).unwrap();

    // Fake real git in real-bin to test resolve_real_program.
    let fake_git = fake_bin_dir.join("git");
    fs::write(&fake_git, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();

    let created = generate_shims(&shim_dir, &fake_swarmoo, DEFAULT_SHIM_TOOLS).unwrap();
    assert!(created.contains(&shim_dir.join("git")));

    let raw_path = env::join_paths([shim_dir.as_path(), fake_bin_dir.as_path(), shim_dir.as_path()])
        .unwrap();
    let shim_env = build_shim_env(&shim_dir, &raw_path);

    let child_entries: Vec<_> = env::split_paths(&shim_env.child_path).collect();
    assert_eq!(child_entries[0], shim_dir);
    assert_eq!(child_entries[1], fake_bin_dir);
    assert_eq!(child_entries.len(), 2, "duplicate shim dir must be stripped");

    let stripped = strip_shim_dir_from_path(&raw_path, &shim_dir);
    assert_eq!(
        env::split_paths(&stripped).collect::<Vec<_>>(),
        vec![fake_bin_dir.clone()]
    );
    assert_eq!(shim_env.real_path, stripped);

    // resolve_real_program must find the real git, never the shim.
    assert_eq!(
        resolve_real_program("git", &shim_env.real_path),
        Some(fake_git)
    );

    // Execute the generated git shim directly via PATH lookup.
    let output = Command::new("git")
        .arg("status")
        .arg("--short")
        .env("PATH", &shim_env.child_path)
        .env("SWARMOO_REAL_PATH", &shim_env.real_path)
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ARGS=__shim git status --short"), "stdout={stdout}");
    assert!(
        stdout.contains(&format!("REAL={}", fake_bin_dir.display())),
        "stdout={stdout}"
    );
    assert!(!stdout.contains(&shim_dir.to_string_lossy().into_owned()));

    // Empty PATH returns None cleanly.
    assert_eq!(resolve_real_program("git", &OsString::new()), None);
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|i| (*i).to_string()).collect()
}

fn init_repo(dir: &Path, branch: &str) {
    fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .env("LC_ALL", "C")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", branch]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test User"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() {}\n").unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
}

#[test]
fn tiered_mode_allows_safe_worktree_ops_and_intercepts_guarded_commands() {
    let tmp = TempDir::new().unwrap();
    let wt = tmp.path().join("wt");
    init_repo(&wt, "worker/feat");
    let allowlist = s(&["src/**"]);
    let ctx = CommandContext {
        mode: PolicyMode::from(SafetyMode::Tiered),
        worktree_root: &wt,
        cwd: &wt,
        primary_branch: Some("main"),
        write_allowlist: &allowlist,
    };

    let safe_git = SAFE_GIT_ARGS.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();

    // Safe git ops & local builds/tests auto-allow (git always gets SAFE_GIT_ARGS).
    for args in [&["status"][..], &["diff"][..], &["add", "src/lib.rs"][..]] {
        assert_eq!(
            evaluate_command(&ctx, "git", &s(args)),
            CommandVerdict::Allow {
                extra_args: safe_git.clone(),
                reason: None,
            }
        );
    }
    assert_eq!(
        evaluate_command(&ctx, "cargo", &s(&["test", "-p", "demo"])),
        CommandVerdict::Allow {
            extra_args: vec![],
            reason: None,
        }
    );

    // Local git commit within allowlist is allowed.
    fs::write(wt.join("src/lib.rs"), "pub fn v() -> u8 { 1 }\n").unwrap();
    assert_eq!(
        evaluate_command(&ctx, "git", &s(&["commit", "-m", "ok"])),
        CommandVerdict::Allow {
            extra_args: safe_git.clone(),
            reason: None,
        }
    );

    // Local git commit with out-of-allowlist modification is intercepted.
    fs::write(wt.join("Cargo.toml"), "[package]\nname = \"bad\"\n").unwrap();
    match evaluate_command(&ctx, "git", &s(&["commit", "-m", "bad"])) {
        CommandVerdict::ApprovalRequired { reason } => {
            assert!(reason.contains("Cargo.toml"), "reason={reason}");
        }
        other => panic!("expected ApprovalRequired for allowlist violation, got {other:?}"),
    }

    // Guarded git commands require approval.
    for args in [
        &["push", "origin", "worker/feat"][..],
        &["reset", "--hard", "HEAD~1"][..],
        &["clean", "-fd"][..],
        &["merge", "main"][..],
        &["-c", "core.hooksPath=/tmp/evil", "status"][..],
        &["-c", "core.fsmonitor=true", "status"][..],
    ] {
        assert!(
            matches!(
                evaluate_command(&ctx, "git", &s(args)),
                CommandVerdict::ApprovalRequired { .. }
            ),
            "expected ApprovalRequired for git {:?}",
            args
        );
    }

    // Merge into primary branch when checked out on main requires approval.
    let main_wt = tmp.path().join("main-wt");
    init_repo(&main_wt, "main");
    let main_ctx = CommandContext {
        mode: PolicyMode::Tiered,
        worktree_root: &main_wt,
        cwd: &main_wt,
        primary_branch: Some("main"),
        write_allowlist: &[],
    };
    assert!(matches!(
        evaluate_command(&main_ctx, "git", &s(&["merge", "worker/feat"])),
        CommandVerdict::ApprovalRequired { .. }
    ));

    // rm inside worktree is allowed; escaping worktree root requires approval.
    fs::write(wt.join("tmp.txt"), "x").unwrap();
    assert!(matches!(
        evaluate_command(&ctx, "rm", &s(&["tmp.txt"])),
        CommandVerdict::Allow { .. }
    ));
    for rm_args in [
        &["-rf", "../other"][..],
        &["-rf", "/tmp/something"][..],
        &["-rf", "/"][..],
    ] {
        assert!(
            matches!(
                evaluate_command(&ctx, "rm", &s(rm_args)),
                CommandVerdict::ApprovalRequired { .. }
            ),
            "expected ApprovalRequired for rm {:?}",
            rm_args
        );
    }

    // Symlink inside worktree pointing outside must be caught as escaping root.
    #[cfg(unix)]
    {
        let outside = tmp.path().join("outside-dir");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, wt.join("link-out")).unwrap();
        assert!(matches!(
            evaluate_command(&ctx, "rm", &s(&["-rf", "link-out/secret"])),
            CommandVerdict::ApprovalRequired { .. }
        ));
    }

    // External side-effect commands require approval.
    for (prog, args) in [
        ("curl", &["https://example.com"][..]),
        ("wget", &["https://example.com"][..]),
        ("gh", &["pr", "create"][..]),
        ("ssh", &["host"][..]),
        ("sudo", &["ls"][..]),
        ("cargo", &["publish"][..]),
        ("npm", &["publish"][..]),
    ] {
        assert!(
            matches!(
                evaluate_command(&ctx, prog, &s(args)),
                CommandVerdict::ApprovalRequired { .. }
            ),
            "expected ApprovalRequired for {prog} {:?}",
            args
        );
    }
}

#[test]
fn yolo_allows_guarded_commands_while_keeping_safe_git_flags() {
    let tmp = TempDir::new().unwrap();
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let ctx = CommandContext {
        mode: PolicyMode::from(SafetyMode::Yolo),
        worktree_root: &wt,
        cwd: &wt,
        primary_branch: Some("main"),
        write_allowlist: &[],
    };
    let safe_git = SAFE_GIT_ARGS.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();

    assert_eq!(
        evaluate_command(&ctx, "git", &s(&["push", "origin", "main"])),
        CommandVerdict::Allow {
            extra_args: safe_git.clone(),
            reason: None,
        }
    );
    assert_eq!(
        evaluate_command(&ctx, "git", &s(&["reset", "--hard"])),
        CommandVerdict::Allow {
            extra_args: safe_git,
            reason: None,
        }
    );
    assert_eq!(
        evaluate_command(&ctx, "rm", &s(&["-rf", "/tmp/outside"])),
        CommandVerdict::Allow {
            extra_args: vec![],
            reason: None,
        }
    );
    assert_eq!(
        evaluate_command(&ctx, "curl", &s(&["https://example.com"])),
        CommandVerdict::Allow {
            extra_args: vec![],
            reason: None,
        }
    );
}

#[test]
fn readonly_mode_denies_mutating_commands_and_allows_reads() {
    let tmp = TempDir::new().unwrap();
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&wt).unwrap();
    let ctx = CommandContext {
        mode: PolicyMode::ReadOnly,
        worktree_root: &wt,
        cwd: &wt,
        primary_branch: Some("main"),
        write_allowlist: &[],
    };
    let safe_git = SAFE_GIT_ARGS.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();

    for (prog, args) in [
        ("git", &["commit", "-m", "nope"][..]),
        ("git", &["push"][..]),
        ("git", &["reset", "--hard"][..]),
        ("git", &["add", "."][..]),
        ("git", &["checkout", "-b", "x"][..]),
        ("git", &["branch", "-D", "x"][..]),
        ("rm", &["README.md"][..]),
        ("mv", &["a", "b"][..]),
        ("cp", &["a", "b"][..]),
        ("touch", &["new"][..]),
        ("mkdir", &["dir"][..]),
        ("curl", &["https://example.com"][..]),
        ("gh", &["pr", "merge", "1"][..]),
        ("sed", &["-i", "s/a/b/", "file"][..]),
    ] {
        assert!(
            matches!(
                evaluate_command(&ctx, prog, &s(args)),
                CommandVerdict::Deny { .. }
            ),
            "expected Deny for {prog} {:?}",
            args
        );
    }

    for args in [&["status"][..], &["diff"][..], &["log", "-n", "5"][..], &["show", "HEAD"][..]] {
        assert_eq!(
            evaluate_command(&ctx, "git", &s(args)),
            CommandVerdict::Allow {
                extra_args: safe_git.clone(),
                reason: None,
            }
        );
    }
    assert!(matches!(
        evaluate_command(&ctx, "cat", &s(&["README.md"])),
        CommandVerdict::Allow { .. }
    ));
}

#[test]
fn tiered_mode_allows_disabling_git_hooks_and_non_recursive_temp_cleanup() {
    let tmp = TempDir::new().unwrap();
    let wt = tmp.path().join("wt");
    init_repo(&wt, "worker/feat");
    let ctx = CommandContext {
        mode: PolicyMode::Tiered,
        worktree_root: &wt,
        cwd: &wt,
        primary_branch: Some("main"),
        write_allowlist: &[],
    };

    // Disabling hooksPath/fsmonitor (used by Claude Code startup) is safe and allowed.
    assert!(matches!(
        evaluate_command(
            &ctx,
            "git",
            &s(&[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=",
                "remote",
                "get-url",
                "origin"
            ])
        ),
        CommandVerdict::Allow { .. }
    ));

    // Enabling custom hooksPath or fsmonitor remains blocked.
    assert!(matches!(
        evaluate_command(&ctx, "git", &s(&["-c", "core.hooksPath=/tmp/evil", "status"])),
        CommandVerdict::ApprovalRequired { .. }
    ));
    assert!(matches!(
        evaluate_command(&ctx, "git", &s(&["-c", "core.fsmonitor=evil.sh", "status"])),
        CommandVerdict::ApprovalRequired { .. }
    ));

    // Non-recursive rm of a temp file inside std::env::temp_dir() is allowed.
    let tmp_hook = std::env::temp_dir().join("swarmoo-test-hook.tmp");
    assert!(matches!(
        evaluate_command(&ctx, "rm", &s(&["-f", tmp_hook.to_str().unwrap()])),
        CommandVerdict::Allow { .. }
    ));

    // Recursive rm of an ephemeral mktemp-style subdir inside temp_dir() is allowed,
    // while temp root itself, /tmp, traversal, and symlink-out stay ApprovalRequired.
    let tmp_root = std::env::temp_dir();
    let ephemeral = tmp_root.join("tmp.abc12345");
    assert!(matches!(
        evaluate_command(&ctx, "rm", &s(&["-rf", ephemeral.to_str().unwrap()])),
        CommandVerdict::Allow { .. }
    ));
    let parent_escape = format!("{}/../outside", tmp_root.display());
    for blocked in [
        tmp_root.to_str().unwrap(),
        "/tmp",
        "/tmp/something",
        parent_escape.as_str(),
    ] {
        assert!(
            matches!(
                evaluate_command(&ctx, "rm", &s(&["-rf", blocked])),
                CommandVerdict::ApprovalRequired { .. }
            ),
            "expected ApprovalRequired for rm -rf {blocked}"
        );
    }
    #[cfg(unix)]
    {
        let escape_link_dir = tempfile::tempdir_in(&tmp_root).unwrap();
        let link = escape_link_dir.path().join("escape");
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        assert!(matches!(
            evaluate_command(&ctx, "rm", &s(&["-rf", link.to_str().unwrap()])),
            CommandVerdict::ApprovalRequired { .. }
        ));
    }
}
