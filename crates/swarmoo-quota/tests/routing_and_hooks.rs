use std::fs;
use std::path::PathBuf;

use chrono::{Duration, TimeZone, Utc};
use swarmoo_core::{
    EngineKind, ModelSlot, ModelTieringConfig, QuotaSnapshot, QuotaWindow, ResetCardHookConfig,
    SlotModelConfig,
};
use swarmoo_quota::{
    AccountCandidate, FixtureProbeEnv, HandoffError, HandoffRequest, QuotaRoots,
    ResetHookScheduler, TieringError, is_flagship_model, merge_project_tiering, needs_handoff,
    resolve_slot, resolve_slot_with_override, select_handoff, validate_tiering,
};
use tempfile::TempDir;

#[test]
fn model_tiering_locks_summarizer_to_cheap_models_unless_explicitly_allowed() {
    let default_cfg = ModelTieringConfig::default();
    validate_tiering(&default_cfg).expect("default tiering must be valid");

    let summarizer = resolve_slot(&default_cfg, ModelSlot::AutomationSummarizer).unwrap();
    assert!(summarizer.model.is_empty());
    assert!(!summarizer.is_flagship);

    // Flagship overrides rejected on AutomationSummarizer by default.
    assert!(matches!(
        resolve_slot_with_override(
            &default_cfg,
            ModelSlot::AutomationSummarizer,
            Some("claude-opus-4-6")
        ),
        Err(TieringError::FlagshipDenied {
            slot: ModelSlot::AutomationSummarizer,
            ..
        })
    ));
    assert!(matches!(
        resolve_slot_with_override(&default_cfg, ModelSlot::AutomationSummarizer, Some("gpt-5")),
        Err(TieringError::FlagshipDenied { .. })
    ));

    // Cheap models with flagship prefix (e.g. gpt-4o-mini) remain allowed.
    let mini = resolve_slot_with_override(
        &default_cfg,
        ModelSlot::AutomationSummarizer,
        Some("gpt-4o-mini"),
    )
    .expect("gpt-4o-mini is cheap");
    assert!(!mini.is_flagship);
    assert!(is_flagship_model("claude-opus-4-6"));
    assert!(is_flagship_model("gemini-2.5-pro"));
    assert!(!is_flagship_model("claude-haiku-4-5"));
    assert!(!is_flagship_model("gemini-2.5-flash"));

    // Explicit allow_flagship opt-in permits flagship dispatch.
    let mut override_cfg = default_cfg.clone();
    override_cfg.automation_summarizer = SlotModelConfig {
        model: "claude-opus-4-6".into(),
        allow_flagship: true,
        ..Default::default()
    };
    let merged = merge_project_tiering(&default_cfg, Some(&override_cfg));
    let allowed = resolve_slot(&merged, ModelSlot::AutomationSummarizer).unwrap();
    assert!(allowed.is_flagship);
    assert_eq!(allowed.model, "claude-opus-4-6");

    // Engine-specific models + effort resolve safely per engine within one slot.
    let mut eng_cfg = default_cfg.clone();
    eng_cfg.coder = SlotModelConfig {
        model: String::new(),
        allow_flagship: true,
        effort: Some("low".into()),
        engine_models: [
            (EngineKind::ClaudeCode, "claude-haiku-4-5".into()),
            (EngineKind::Codex, "gpt-5-mini".into()),
            (EngineKind::Agy, "gemini-3.1-flash-lite".into()),
        ]
        .into_iter()
        .collect(),
    };
    let claude = swarmoo_quota::resolve_slot_for_engine(&eng_cfg, ModelSlot::Coder, EngineKind::ClaudeCode).unwrap();
    assert_eq!(claude.model, "claude-haiku-4-5");
    assert_eq!(claude.effort.as_deref(), Some("low"));
    let codex = swarmoo_quota::resolve_slot_for_engine(&eng_cfg, ModelSlot::Coder, EngineKind::Codex).unwrap();
    assert_eq!(codex.model, "gpt-5-mini");
    assert_eq!(codex.effort.as_deref(), Some("low"));
    let agy = swarmoo_quota::resolve_slot_for_engine(&eng_cfg, ModelSlot::Coder, EngineKind::Agy).unwrap();
    assert_eq!(agy.model, "gemini-3.1-flash-lite");
    assert_eq!(agy.effort.as_deref(), Some("low"));

    // Unapproved flagship inside engine_models is rejected by validate_tiering.
    eng_cfg.automation_summarizer.engine_models.insert(EngineKind::ClaudeCode, "claude-opus-4-6".into());
    assert!(matches!(
        swarmoo_quota::validate_tiering(&eng_cfg),
        Err(TieringError::FlagshipDenied { slot: ModelSlot::AutomationSummarizer, .. })
    ));
}

#[test]
fn hot_handoff_prefers_same_engine_alt_account_then_cross_engine_and_excludes_blocked() {
    let candidates = vec![
        AccountCandidate {
            engine: EngineKind::Codex,
            account_profile: Some("primary".into()),
            config_dir: Some(PathBuf::from("/profiles/codex-primary")),
            cost_rank: 1,
        },
        AccountCandidate {
            engine: EngineKind::Codex,
            account_profile: Some("backup-expensive".into()),
            config_dir: Some(PathBuf::from("/profiles/codex-backup-exp")),
            cost_rank: 5,
        },
        AccountCandidate {
            engine: EngineKind::Codex,
            account_profile: Some("backup-cheap".into()),
            config_dir: Some(PathBuf::from("/profiles/codex-backup-cheap")),
            cost_rank: 2,
        },
        AccountCandidate {
            engine: EngineKind::ClaudeCode,
            account_profile: Some("alt".into()),
            config_dir: Some(PathBuf::from("/profiles/claude-alt")),
            cost_rank: 0,
        },
        AccountCandidate {
            engine: EngineKind::OpenCode,
            account_profile: None,
            config_dir: None,
            cost_rank: 0,
        },
    ];

    let snap = QuotaSnapshot {
        captured_at: 1000,
        windows: vec![
            QuotaWindow {
                engine: EngineKind::Codex,
                account_profile: Some("primary".into()),
                window: "5h".into(),
                remaining_pct: 3.0,
                resets_at_epoch_secs: Some(4600),
                rate_limited: false,
                source: "codex_jsonl".into(),
            },
            QuotaWindow {
                engine: EngineKind::Codex,
                account_profile: Some("backup-cheap".into()),
                window: "5h".into(),
                remaining_pct: 40.0,
                resets_at_epoch_secs: Some(4600),
                rate_limited: false,
                source: "codex_jsonl".into(),
            },
        ],
        blocked_engines: vec![EngineKind::OpenCode],
    };

    let reason = needs_handoff(&snap, EngineKind::Codex, Some("primary"), 5.0)
        .expect("primary breaches reserve_percent");
    let decision = select_handoff(HandoffRequest {
        current_engine: EngineKind::Codex,
        current_profile: Some("primary"),
        candidates: &candidates,
        snapshot: &snap,
        reserve_percent: 5.0,
        slot: ModelSlot::Coder,
        branch: "feat/worker-42",
        reason: &reason,
    })
    .expect("should pick same-engine cheap backup first");

    assert!(decision.same_engine);
    assert_eq!(decision.target_engine, EngineKind::Codex);
    assert_eq!(decision.target_profile.as_deref(), Some("backup-cheap"));
    assert_eq!(
        decision.env_overrides,
        vec![("CODEX_HOME".into(), "/profiles/codex-backup-cheap".into())]
    );
    assert!(decision.instructions.contains("feat/worker-42"));
    assert!(decision.instructions.contains("handoff.md"));

    // Now block all Codex accounts; selector must cross-engine to ClaudeCode and skip OpenCode.
    let mut blocked_snap = snap.clone();
    blocked_snap.blocked_engines.push(EngineKind::Codex);
    let cross = select_handoff(HandoffRequest {
        current_engine: EngineKind::Codex,
        current_profile: Some("primary"),
        candidates: &candidates,
        snapshot: &blocked_snap,
        reserve_percent: 5.0,
        slot: ModelSlot::Coder,
        branch: "feat/worker-42",
        reason: "codex stopped",
    })
    .expect("should fall back to ClaudeCode");

    assert!(!cross.same_engine);
    assert_eq!(cross.target_engine, EngineKind::ClaudeCode);
    assert_eq!(
        cross.env_overrides,
        vec![("CLAUDE_CONFIG_DIR".into(), "/profiles/claude-alt".into())]
    );

    // Block ClaudeCode too -> NoHealthyTarget.
    blocked_snap.blocked_engines.push(EngineKind::ClaudeCode);
    assert!(matches!(
        select_handoff(HandoffRequest {
            current_engine: EngineKind::Codex,
            current_profile: Some("primary"),
            candidates: &candidates,
            snapshot: &blocked_snap,
            reserve_percent: 5.0,
            slot: ModelSlot::Coder,
            branch: "feat/worker-42",
            reason: "all blocked",
        }),
        Err(HandoffError::NoHealthyTarget { .. })
    ));
}

#[cfg(unix)]
#[test]
fn reset_card_hook_fires_local_script_and_suppresses_during_cooldown() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let log_file = tmp.path().join("invocations.log");
    let script = tmp.path().join("reset-card.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$1:$SWARMOO_RESET_WINDOW:$SWARMOO_RESET_REMAINING_PCT\" >> '{}'\necho ok\n",
            log_file.display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    let now = Utc.with_ymd_and_hms(2026, 12, 26, 9, 0, 0).unwrap();
    let env = FixtureProbeEnv::new(now, QuotaRoots::default()).with_passthrough_commands(true);
    let hooks = vec![ResetCardHookConfig {
        engine: EngineKind::Codex,
        account_profile: Some("work".into()),
        command: script.to_string_lossy().into_owned(),
        args: vec!["renew".into()],
        trigger_remaining_pct: 15.0,
        trigger_window: "5h".into(),
        cooldown_secs: 300,
    }];

    let above = QuotaSnapshot {
        captured_at: now.timestamp(),
        windows: vec![QuotaWindow {
            engine: EngineKind::Codex,
            account_profile: Some("work".into()),
            window: "5h".into(),
            remaining_pct: 25.0,
            resets_at_epoch_secs: None,
            rate_limited: false,
            source: "codex_jsonl".into(),
        }],
        blocked_engines: vec![],
    };

    let mut scheduler = ResetHookScheduler::new();
    assert!(scheduler.evaluate(&env, &hooks, &above).is_empty());
    assert!(!log_file.exists());

    let low = QuotaSnapshot {
        captured_at: now.timestamp(),
        windows: vec![QuotaWindow {
            engine: EngineKind::Codex,
            account_profile: Some("work".into()),
            window: "5h".into(),
            remaining_pct: 10.0,
            resets_at_epoch_secs: None,
            rate_limited: false,
            source: "codex_jsonl".into(),
        }],
        blocked_engines: vec![],
    };

    // First low observation fires script.
    let first = scheduler.evaluate(&env, &hooks, &low);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].as_ref().unwrap().exit_code, 0);

    // Repeating within cooldown (120s < 300s) is suppressed.
    env.advance(Duration::seconds(120));
    assert!(scheduler.evaluate(&env, &hooks, &low).is_empty());

    // After cooldown expires (300s total), script fires a second time.
    env.advance(Duration::seconds(180));
    let second = scheduler.evaluate(&env, &hooks, &low);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].as_ref().unwrap().exit_code, 0);

    let lines: Vec<String> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines, vec!["renew:5h:10.0", "renew:5h:10.0"]);
}
