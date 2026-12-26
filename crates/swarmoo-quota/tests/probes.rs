use std::fs;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use std::io;
use swarmoo_core::{Config, EngineKind, StopHookConfig};
use swarmoo_quota::{
    ExitStatus, FixtureProbeEnv, ProbeEnv, QuotaRoots, RateLimitMatcher, StopCheck,
    evaluate_stop_hook, parse_agy_usage_json, parse_claude_logs, parse_codex_file, parse_reset_utc,
    probe_all,
};
use tempfile::TempDir;

#[test]
fn codex_jsonl_extracts_five_hour_and_weekly_windows_and_skips_bad_entries() {
    let tmp = TempDir::new().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let future_5h = (now + chrono::Duration::hours(2)).timestamp();
    let future_week = (now + chrono::Duration::days(4)).timestamp();

    let path = tmp.path().join("rollout-2026.jsonl");
    let body = format!(
        concat!(
            "{{\"type\":\"session_meta\"}}\n",
            "{{\"rate_limits\":{{\"primary\":{{\"used_percent\":10.0,\"resets_at\":{future_5h}}}}}}}\n",
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":44.0,\"window_minutes\":300,\"resets_at\":{future_5h}}},\"secondary\":{{\"used_percent\":17.5,\"resets_at\":{future_week}}},\"rate_limit_reached_type\":null}}}}}}\n",
            "{{\"rate_limits\":[]}}\n",
            "{{\"rate_limits\":false}}\n",
            "{{\"rate_limits\":{{}}}}\n",
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":null}}}}\n"
        ),
        future_5h = future_5h,
        future_week = future_week
    );
    fs::write(&path, body).unwrap();

    let windows = parse_codex_file(&path, Some("work".into()), now).expect("codex windows");
    assert_eq!(windows.len(), 2);

    let five_h = windows.iter().find(|w| w.window == "5h").unwrap();
    assert_eq!(five_h.engine, EngineKind::Codex);
    assert_eq!(five_h.account_profile.as_deref(), Some("work"));
    assert!((five_h.remaining_pct - 56.0).abs() < 0.01);
    assert_eq!(five_h.resets_at_epoch_secs, Some(future_5h));
    assert!(!five_h.rate_limited);
    assert_eq!(five_h.source, "codex_jsonl");

    let weekly = windows.iter().find(|w| w.window == "weekly").unwrap();
    assert!((weekly.remaining_pct - 82.5).abs() < 0.01);
    assert_eq!(weekly.resets_at_epoch_secs, Some(future_week));
    assert!(!weekly.rate_limited);
}

#[test]
fn codex_zst_extracts_blocked_and_expired_windows_via_probe_all() {
    let tmp = TempDir::new().unwrap();
    let sessions_dir = tmp.path().join("sessions").join("2026");
    fs::create_dir_all(&sessions_dir).unwrap();

    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let expired = (now - chrono::Duration::minutes(10)).timestamp();
    let future_week = (now + chrono::Duration::days(3)).timestamp();

    let raw = format!(
        "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":100.0,\"resets_at\":{expired}}},\"secondary\":{{\"used_percent\":100.0,\"resets_at\":{future_week}}},\"rate_limit_reached_type\":\"usage_limit\"}}}}}}\n"
    );
    let compressed = compress_to_vec(raw.as_bytes(), CompressionLevel::Fastest);
    fs::write(sessions_dir.join("rollout.jsonl.zst"), compressed).unwrap();

    let roots = QuotaRoots {
        codex_homes: vec![tmp.path().to_path_buf()],
        claude_config_dirs: vec![],
        agy_bin: None,
    };
    let env = FixtureProbeEnv::new(now, roots);
    assert_eq!(env.now_utc(), now);

    let snap = probe_all(&env, &Config::default());
    assert_eq!(snap.captured_at, now.timestamp());

    let five_h = snap.windows.iter().find(|w| w.window == "5h").unwrap();
    assert!((five_h.remaining_pct - 100.0).abs() < 0.01);
    assert_eq!(five_h.resets_at_epoch_secs, None);
    assert!(!five_h.rate_limited);
    assert_eq!(five_h.source, "codex_zst");

    let weekly = snap.windows.iter().find(|w| w.window == "weekly").unwrap();
    assert!((weekly.remaining_pct - 0.0).abs() < 0.01);
    assert_eq!(weekly.resets_at_epoch_secs, Some(future_week));
    assert!(weekly.rate_limited);
    assert_eq!(snap.blocked_engines, vec![EngineKind::Codex]);

    let _: PathBuf = env.quota_roots().codex_homes[0].clone();
}

#[test]
fn claude_error_tail_detects_active_limit_and_clears_after_assistant_reply() {
    let tmp = TempDir::new().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();

    let active = tmp.path().join("session-active.jsonl");
    fs::write(
        &active,
        concat!(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-26T08:50:00Z\",\"isApiErrorMessage\":true,\"message\":{\"content\":\"You have hit your limit · resets at 2026-12-26 11:30:00 UTC\"}}\n"
        ),
    )
    .unwrap();

    let win = parse_claude_logs(&[active.clone()], Some("personal".into()), now, &[])
        .expect("claude window");
    assert_eq!(win.engine, EngineKind::ClaudeCode);
    assert_eq!(win.account_profile.as_deref(), Some("personal"));
    assert!(win.rate_limited);
    assert!((win.remaining_pct - 0.0).abs() < 0.01);
    assert_eq!(
        win.resets_at_epoch_secs,
        Some(Utc.with_ymd_and_hms(2026, 12, 26, 11, 30, 0).unwrap().timestamp())
    );
    assert_eq!(win.source, "claude_error_tail");

    let cleared = tmp.path().join("session-cleared.jsonl");
    fs::write(
        &cleared,
        concat!(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-26T08:50:00Z\",\"isApiErrorMessage\":true,\"message\":{\"content\":[{\"text\":\"You have hit your limit · resets in 2h\"}]}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-26T08:55:00Z\",\"message\":{\"content\":\"Back online.\"}}\n"
        ),
    )
    .unwrap();
    let cleared_win =
        parse_claude_logs(&[cleared], None, now, &[]).expect("cleared claude window");
    assert!(!cleared_win.rate_limited);
    assert!((cleared_win.remaining_pct - 100.0).abs() < 0.01);
    assert_eq!(cleared_win.resets_at_epoch_secs, None);

    // After recovery timestamp passes, active log is no longer rate-limited.
    let after = Utc.with_ymd_and_hms(2026, 12, 26, 12, 0, 0).unwrap();
    let recovered = parse_claude_logs(&[active], None, after, &[]).expect("recovered window");
    assert!(!recovered.rate_limited);
    assert!((recovered.remaining_pct - 100.0).abs() < 0.01);
}

#[test]
fn rate_limit_matcher_and_reset_parser_cover_tier2_streams() {
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let matcher = RateLimitMatcher::new(&[r"(?i)custom_throttle_sentinel".into()]);

    assert!(matcher.hit("HTTP 429 too many requests", ExitStatus::Failed, 26));
    assert!(!matcher.hit("HTTP 429 too many requests", ExitStatus::Ok, 26));
    assert!(matcher.hit("rate limit exceeded", ExitStatus::Ok, 200));
    assert!(!matcher.hit("rate limit exceeded", ExitStatus::Ok, 5000));
    assert!(matcher.hit("Your workspace is out of credits", ExitStatus::Failed, 34));
    assert!(matcher.hit("custom_throttle_sentinel fired", ExitStatus::Ok, 40));
    assert!(!matcher.hit("all tests passed", ExitStatus::Ok, 16));

    assert_eq!(
        parse_reset_utc("resets in 1h30m", now),
        Some(now + chrono::Duration::minutes(90))
    );
    assert_eq!(
        parse_reset_utc("Try again at 2026-12-26T10:45:00Z", now),
        Some(Utc.with_ymd_and_hms(2026, 12, 26, 10, 45, 0).unwrap())
    );
    assert_eq!(
        parse_reset_utc("You have hit your limit |1798282800", now).map(|t| t.timestamp()),
        Some(1_798_282_800)
    );
    assert_eq!(
        parse_reset_utc("resets 11:30 UTC", now),
        Some(Utc.with_ymd_and_hms(2026, 12, 26, 11, 30, 0).unwrap())
    );
}

#[test]
fn agy_usage_json_parses_five_hour_and_weekly_and_ignores_expired_zero_group() {
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let expired = (now - chrono::Duration::minutes(5)).to_rfc3339();
    let reset_5h = (now + chrono::Duration::hours(3)).to_rfc3339();
    let reset_week = (now + chrono::Duration::days(5)).to_rfc3339();

    let payload = serde_json::json!({
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Gemini Models",
                        "description": "Gemini models",
                        "buckets": [
                            { "id": "gemini-5h", "window": "5h", "remaining_fraction": 0.0, "reset_time": expired },
                            { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.90, "reset_time": reset_week }
                        ]
                    },
                    {
                        "name": "Claude and GPT models",
                        "description": "Claude Sonnet and GPT",
                        "buckets": [
                            { "id": "3p-5h", "window": "5h", "remaining_fraction": 0.42, "reset_time": reset_5h },
                            { "id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.77, "reset_time": reset_week }
                        ]
                    }
                ]
            }
        }
    });

    // Most constrained non-expired group is Claude and GPT (0.42 < 0.90).
    let windows = parse_agy_usage_json(&payload.to_string(), None, now).expect("agy windows");
    let five_h = windows.iter().find(|w| w.window == "5h").unwrap();
    let weekly = windows.iter().find(|w| w.window == "weekly").unwrap();
    assert_eq!(five_h.engine, EngineKind::Agy);
    assert!((five_h.remaining_pct - 42.0).abs() < 0.01);
    assert!(!five_h.rate_limited);
    assert_eq!(five_h.source, "agy_usage:Claude and GPT models");
    assert!((weekly.remaining_pct - 77.0).abs() < 0.01);

    // Explicit model selector picks Gemini even though its 5h window just expired back to 100%.
    let gemini = parse_agy_usage_json(&payload.to_string(), Some("gemini-pro"), now).unwrap();
    let g5 = gemini.iter().find(|w| w.window == "5h").unwrap();
    assert!((g5.remaining_pct - 100.0).abs() < 0.01);
    assert_eq!(g5.resets_at_epoch_secs, None);
    assert!(!g5.rate_limited);

    // Via FixtureProbeEnv::run_probe_cmd inside probe_all.
    let env = FixtureProbeEnv::new(
        now,
        QuotaRoots {
            codex_homes: vec![],
            claude_config_dirs: vec![],
            agy_bin: Some(PathBuf::from("agy-fixture")),
        },
    );
    env.stub_cmd(
        "agy-fixture",
        &["usage", "--json"],
        0,
        payload.to_string().into_bytes(),
    );
    let snap = probe_all(&env, &Config::default());
    assert_eq!(snap.windows.len(), 2);
    assert!(snap.blocked_engines.is_empty());
}

#[test]
fn stop_hooks_are_strictly_fail_closed_and_block_engine_in_probe_all() {
    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let env = FixtureProbeEnv::new(now, QuotaRoots::default());

    let ok_hook = StopHookConfig {
        command: "hook-ok".into(),
        args: vec![],
    };
    env.stub_cmd("hook-ok", &[], 0, br#"{"stop":false}"#.to_vec());
    assert_eq!(
        evaluate_stop_hook(&env, &ok_hook, &[]),
        StopCheck::Continue { recheck_at: None }
    );

    let stop_hook = StopHookConfig {
        command: "hook-stop".into(),
        args: vec!["--check".into()],
    };
    env.stub_cmd(
        "hook-stop",
        &["--check"],
        0,
        br#"{"stop":true,"recheck_at":"2026-12-26T10:00:00Z"}"#.to_vec(),
    );
    assert!(evaluate_stop_hook(&env, &stop_hook, &[]).is_blocked());

    let bad_exit = StopHookConfig {
        command: "hook-nonzero".into(),
        args: vec![],
    };
    env.stub_cmd("hook-nonzero", &[], 2, br#"{"stop":false}"#.to_vec());
    assert!(matches!(
        evaluate_stop_hook(&env, &bad_exit, &[]),
        StopCheck::Failed { .. }
    ));

    let bad_json = StopHookConfig {
        command: "hook-bad-json".into(),
        args: vec![],
    };
    env.stub_cmd("hook-bad-json", &[], 0, b"not-json".to_vec());
    assert!(matches!(
        evaluate_stop_hook(&env, &bad_json, &[]),
        StopCheck::Failed { .. }
    ));

    let missing = StopHookConfig {
        command: "hook-missing".into(),
        args: vec![],
    };
    env.stub_cmd_error("hook-missing", &[], io::ErrorKind::NotFound);
    assert!(matches!(
        evaluate_stop_hook(&env, &missing, &[]),
        StopCheck::Failed { .. }
    ));

    let mut cfg = Config::default();
    cfg.stops.insert("opencode".into(), bad_exit);
    cfg.stops.insert("pi".into(), ok_hook);
    cfg.stops.insert("dsh-tui".into(), stop_hook);

    let snap = probe_all(&env, &cfg);
    assert!(snap.blocked_engines.contains(&EngineKind::OpenCode));
    assert!(snap.blocked_engines.contains(&EngineKind::DshTui));
    assert!(!snap.blocked_engines.contains(&EngineKind::Pi));
}
