use std::path::Path;
use swarmoo_core::{
    Config, ConfigPatch, CustomLlmApiConfig, EngineKind, Locale, ResetCardHookConfig, SafetyMode,
    SwarmooPaths,
};

#[test]
fn resolves_default_home_and_all_locked_subpaths() {
    let paths = SwarmooPaths::from_env_with_home(None, Some(Path::new("/fake/home").to_path_buf()))
        .unwrap();
    assert_eq!(paths.home(), Path::new("/fake/home/.swarmoo"));
    assert_eq!(paths.config_file(), Path::new("/fake/home/.swarmoo/config.toml"));
    assert_eq!(paths.db_file(), Path::new("/fake/home/.swarmoo/swarmoo.db"));
    assert_eq!(paths.pid_file(), Path::new("/fake/home/.swarmoo/daemon.pid"));
    assert_eq!(paths.prompts_dir(), Path::new("/fake/home/.swarmoo/prompts"));
    assert_eq!(paths.templates_dir(), Path::new("/fake/home/.swarmoo/templates"));
    assert_eq!(
        paths.profile_dir("bot-1"),
        Path::new("/fake/home/.swarmoo/profiles/bot-1")
    );
    assert_eq!(
        paths.shim_dir("bot-1"),
        Path::new("/fake/home/.swarmoo/shims/bot-1")
    );
    assert_eq!(
        paths.worktree_dir("proj-1", "task-a"),
        Path::new("/fake/home/.swarmoo/worktrees/proj-1/task-a")
    );
    assert_eq!(paths.backups_dir(), Path::new("/fake/home/.swarmoo/backups"));
    assert_eq!(paths.logs_dir(), Path::new("/fake/home/.swarmoo/logs"));
    #[cfg(unix)]
    assert_eq!(
        paths.ipc_socket(),
        Path::new("/fake/home/.swarmoo/daemon.sock")
    );
    #[cfg(windows)]
    assert!(paths.ipc_socket().to_string_lossy().starts_with(r"\\.\pipe\swarmoo-"));
}

#[test]
fn respects_swarmoo_home_override_and_produces_absolute_paths_from_root() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_env_with_home(
        Some(tmp.path().to_path_buf()),
        Some(Path::new("/ignored/home").to_path_buf()),
    )
    .unwrap();
    assert_eq!(paths.home(), tmp.path());
    assert!(paths.home().is_absolute());
    assert!(paths.config_file().is_absolute());
    assert!(paths.db_file().is_absolute());
    assert!(paths.prompts_dir().is_absolute());

    let relative = SwarmooPaths::from_home_with_base(Path::new("rel-swarmoo"), Path::new("/"));
    assert_eq!(relative.home(), Path::new("/rel-swarmoo"));
    assert!(relative.db_file().is_absolute());

    paths.ensure_dirs().unwrap();
    for dir in [
        paths.home().to_path_buf(),
        paths.prompts_dir(),
        paths.templates_dir(),
        paths.backups_dir(),
        paths.logs_dir(),
    ] {
        assert!(dir.is_dir(), "missing dir: {}", dir.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(paths.home()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

#[test]
fn config_defaults_match_spec_and_round_trip_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("nested").join("config.toml");

    // Missing file returns defaults without creating a file.
    let cfg = Config::load_from(&cfg_path).unwrap();
    assert_eq!(cfg.default_safety_mode, SafetyMode::Tiered);
    assert!(!cfg.model_tiering.automation_summarizer.allow_flagship);
    assert!(!cfg.remote.enabled);
    assert!(!cfg.sleepytoken.enabled);
    assert_eq!(cfg.sleepytoken.max_reset_window_secs, 7200);
    assert!((cfg.sleepytoken.min_remaining_pct - 20.0).abs() < f32::EPSILON);
    assert!(cfg.sleepytoken.tier1_only);
    assert!(cfg.custom_llm_api.is_none());
    assert!(cfg.reset_card_hooks.is_empty());

    let mut patched = cfg.clone();
    patched.apply_patch(ConfigPatch {
        locale: Some(Locale::Zh),
        custom_llm_api: Some(Some(CustomLlmApiConfig {
            base_url: "http://127.0.0.1:8080/v1".into(),
            model: "local-small".into(),
            api_key_env: None,
        })),
        reset_card_hooks: Some(vec![ResetCardHookConfig {
            engine: EngineKind::Codex,
            account_profile: Some("acct-b".into()),
            command: "/bin/true".into(),
            args: vec!["--renew".into()],
            trigger_remaining_pct: 10.0,
            trigger_window: "5h".into(),
            cooldown_secs: 300,
        }]),
        ..Default::default()
    });
    patched.save_to(&cfg_path).unwrap();

    let reloaded = Config::load_from(&cfg_path).unwrap();
    assert_eq!(reloaded, patched);

    // Invalid TOML must return an error instead of silently falling back to defaults.
    std::fs::write(&cfg_path, "not = [valid toml").unwrap();
    assert!(Config::load_from(&cfg_path).is_err());
}
