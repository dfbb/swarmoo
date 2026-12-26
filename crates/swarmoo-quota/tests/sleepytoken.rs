use std::fs;

use chrono::{Duration, NaiveDate, TimeZone, Utc};
use swarmoo_core::{
    EngineKind, QuotaSnapshot, QuotaWindow, SleepytokenConfig, SleepytokenSourcesConfig,
};
use swarmoo_quota::{
    FixtureProbeEnv, IdeaSource, QuotaRoots, SleepytokenContext, collect_candidates,
    evaluate_trigger, format_branch_name,
};
use tempfile::TempDir;

#[test]
fn sleepytoken_is_disabled_by_default_and_respects_source_checkboxes() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let sessions = tmp.path().join("sessions");
    let notes = tmp.path().join("obsidian");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&sessions).unwrap();
    fs::create_dir_all(&notes).unwrap();

    fs::write(
        repo.join("ROADMAP.md"),
        "- [ ] Add cache invalidation for sk-1234567890abcdefghij\n",
    )
    .unwrap();
    fs::write(repo.join("IDEAS.md"), "IDEA: Export ledger CSV\n").unwrap();
    fs::write(
        sessions.join("bot-1.md"),
        "TODO: Retry flaky hook with password=supersecretvalue\n",
    )
    .unwrap();
    fs::write(
        notes.join("backlog.md"),
        "- [ ] Contact ops@example.com about nightly builds\n",
    )
    .unwrap();

    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let env = FixtureProbeEnv::new(now, QuotaRoots::default());
    env.stub_cmd(
        "gh",
        &[
            "issue",
            "list",
            "--json",
            "number,title,body",
            "--state",
            "open",
        ],
        0,
        serde_json::json!([{
            "number": 7,
            "title": "Fix token ghp_0123456789abcdefghijklm",
            "body": "Use git@github.com:org/repo.git"
        }])
        .to_string()
        .into_bytes(),
    );

    // Default config is disabled -> zero candidates and no gh invocation.
    let default_cfg = SleepytokenConfig::default();
    assert!(!default_cfg.enabled);
    let disabled_ctx = SleepytokenContext {
        project_id: "proj-1",
        repo_path: &repo,
        swarmoo_sessions_dir: Some(&sessions),
        enabled_engines: &[EngineKind::Codex],
        config: &default_cfg,
    };
    assert!(collect_candidates(&env, &disabled_ctx).is_empty());
    assert!(env.recorded_commands().is_empty());

    // Enable only repo_docs + gh_issues -> sessions and markdown_dirs stay untouched.
    let partial_cfg = SleepytokenConfig {
        enabled: true,
        sources: SleepytokenSourcesConfig {
            swarmoo_sessions: false,
            markdown_dirs: vec![],
            repo_docs: true,
            gh_issues: true,
        },
        ..SleepytokenConfig::default()
    };
    let partial = collect_candidates(
        &env,
        &SleepytokenContext {
            config: &partial_cfg,
            ..disabled_ctx
        },
    );
    assert!(partial.iter().all(|c| matches!(
        c.source,
        IdeaSource::RepoDoc | IdeaSource::GhIssue
    )));
    assert!(partial.iter().any(|c| c.text.contains("Export ledger CSV")));
    assert!(!partial.iter().any(|c| c.text.contains("sk-1234567890")));
    assert!(!partial.iter().any(|c| c.text.contains("ghp_0123456789")));
    assert!(partial.iter().any(|c| c.text.contains("git@github.com:org/repo.git")));

    // Enable all sources -> all 4 sources collected and scrubbed.
    let full_cfg = SleepytokenConfig {
        enabled: true,
        sources: SleepytokenSourcesConfig {
            swarmoo_sessions: true,
            markdown_dirs: vec![notes],
            repo_docs: true,
            gh_issues: true,
        },
        ..SleepytokenConfig::default()
    };
    let full = collect_candidates(
        &env,
        &SleepytokenContext {
            config: &full_cfg,
            ..disabled_ctx
        },
    );
    assert!(full.iter().any(|c| c.source == IdeaSource::SwarmooSession));
    assert!(full.iter().any(|c| c.source == IdeaSource::MarkdownNote));
    assert!(full.iter().any(|c| c.source == IdeaSource::RepoDoc));
    assert!(full.iter().any(|c| c.source == IdeaSource::GhIssue));
    for c in &full {
        assert!(!c.text.contains("supersecretvalue"), "leaked password: {}", c.text);
        assert!(!c.text.contains("ops@example.com"), "leaked email: {}", c.text);
        assert!(!c.text.contains("sk-1234567890"), "leaked sk: {}", c.text);
        assert!(!c.text.contains("ghp_0123456789"), "leaked ghp: {}", c.text);
    }
}

#[test]
fn sleepytoken_trigger_enforces_window_threshold_tier1_filter_and_branch_format() {
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let cfg = SleepytokenConfig {
        enabled: true,
        ..SleepytokenConfig::default()
    };
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("TODO.md"), "- [ ] Add Retry Backoff!\n").unwrap();
    let env = FixtureProbeEnv::new(now, QuotaRoots::default());
    let doc_cfg = SleepytokenConfig {
        enabled: true,
        sources: SleepytokenSourcesConfig {
            repo_docs: true,
            ..SleepytokenSourcesConfig::default()
        },
        ..SleepytokenConfig::default()
    };
    let candidates = collect_candidates(
        &env,
        &SleepytokenContext {
            project_id: "p1",
            repo_path: tmp.path(),
            swarmoo_sessions_dir: None,
            enabled_engines: &[EngineKind::Codex],
            config: &doc_cfg,
        },
    );
    assert_eq!(candidates.len(), 1);

    let mk_snap = |engine, remaining_pct, reset_in_secs| QuotaSnapshot {
        captured_at: now.timestamp(),
        windows: vec![QuotaWindow {
            engine,
            account_profile: None,
            window: "5h".into(),
            remaining_pct,
            resets_at_epoch_secs: Some((now + Duration::seconds(reset_in_secs)).timestamp()),
            rate_limited: false,
            source: "fixture".into(),
        }],
        blocked_engines: vec![],
    };

    // >2h remaining time rejected.
    assert!(
        evaluate_trigger(
            &cfg,
            &mk_snap(EngineKind::Codex, 50.0, 7201),
            now,
            &[EngineKind::Codex],
            &candidates,
        )
        .is_none()
    );
    // <20% remaining quota rejected.
    assert!(
        evaluate_trigger(
            &cfg,
            &mk_snap(EngineKind::Codex, 19.9, 3600),
            now,
            &[EngineKind::Codex],
            &candidates,
        )
        .is_none()
    );
    // No opted-in engines rejected.
    assert!(
        evaluate_trigger(
            &cfg,
            &mk_snap(EngineKind::Codex, 20.0, 7200),
            now,
            &[],
            &candidates,
        )
        .is_none()
    );
    // Tier-2 engine rejected by default (tier1_only = true).
    assert!(
        evaluate_trigger(
            &cfg,
            &mk_snap(EngineKind::OpenCode, 60.0, 3600),
            now,
            &[EngineKind::OpenCode],
            &candidates,
        )
        .is_none()
    );

    // Exact boundary (<=2h AND >=20%) triggers on Tier-1 engine.
    let decision = evaluate_trigger(
        &cfg,
        &mk_snap(EngineKind::Codex, 20.0, 7200),
        now,
        &[EngineKind::Codex],
        &candidates,
    )
    .expect("should trigger at exact boundary");
    assert_eq!(decision.engine, EngineKind::Codex);
    assert_eq!(decision.time_to_reset_secs, 7200);
    assert_eq!(decision.branch, "sleepytoken/2026-12-26-add-retry-backoff");

    // Overriding tier1_only permits opted-in Tier-2 engine.
    let allow_t2 = SleepytokenConfig {
        tier1_only: false,
        ..cfg
    };
    let t2 = evaluate_trigger(
        &allow_t2,
        &mk_snap(EngineKind::OpenCode, 40.0, 1800),
        now,
        &[EngineKind::OpenCode],
        &candidates,
    )
    .expect("tier2 allowed when overridden");
    assert_eq!(t2.engine, EngineKind::OpenCode);

    assert_eq!(
        format_branch_name(
            NaiveDate::from_ymd_opt(2026, 12, 26).unwrap(),
            "Fix: Auth / Rate-Limit!"
        ),
        "sleepytoken/2026-12-26-fix-auth-rate-limit"
    );
}
