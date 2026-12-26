use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;

use swarmoo_cli_adapter::{ProfileSpec, build_launch_plan, is_bare_profile_default};
use swarmoo_core::{BotRole, EngineKind, SwarmooPaths};

fn env_map(plan_env: &[(String, String)]) -> BTreeMap<&str, &str> {
    plan_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

#[test]
fn bare_profile_defaults_on_for_workers_and_reviewers() {
    assert!(is_bare_profile_default(BotRole::Worker));
    assert!(is_bare_profile_default(BotRole::Reviewer));
    assert!(!is_bare_profile_default(BotRole::Admin));
}

#[test]
fn claude_bare_profile_disables_extensions_subagents_and_preserves_whitelisted_auth() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo"));
    let src_auth = tmp.path().join("claude-src");
    fs::create_dir_all(&src_auth).unwrap();
    fs::write(src_auth.join(".credentials.json"), "opaque-do-not-parse").unwrap();
    fs::write(src_auth.join("settings.json"), r#"{"hooks":{}}"#).unwrap();

    let plan = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-c".into(),
        project_id: "proj-1".into(),
        engine: EngineKind::ClaudeCode,
        role: BotRole::Reviewer,
        bare_profile: true,
        read_only: true,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin:/bin"),
        shim_dir: Some(paths.shim_dir("bot-c")),
        account_source_dir: Some(src_auth),
        worktree_path: tmp.path().join("wt"),
        model: Some("claude-sonnet".into()),
    })
    .unwrap();

    let env = env_map(&plan.env);
    assert_eq!(env.get("CLAUDE_CODE_DISABLE_AUTO_MEMORY"), Some(&"1"));
    assert_eq!(env.get("SWARMOO_HOME"), Some(&paths.home().to_str().unwrap()));
    assert_eq!(env.get("SWARMOO_BOT_ID"), Some(&"bot-c"));
    assert_eq!(env.get("SWARMOO_PROJECT_ID"), Some(&"proj-1"));
    assert_eq!(env.get("SWARMOO_REAL_PATH"), Some(&"/usr/bin:/bin"));
    assert!(env["PATH"].starts_with(paths.shim_dir("bot-c").to_str().unwrap()));

    let pdir = plan.profile_dir.as_ref().unwrap();
    assert!(pdir.join(".credentials.json").exists());
    assert!(!pdir.join("settings.json").exists());

    assert!(plan.args.contains(&"--strict-mcp-config".to_string()));
    assert!(plan.args.contains(&"--disable-slash-commands".to_string()));
    let ss_idx = plan.args.iter().position(|a| a == "--setting-sources").unwrap();
    assert_eq!(plan.args[ss_idx + 1], "");
    let mcp_path = plan.mcp_config_path.as_ref().unwrap();
    let mcp_json = fs::read_to_string(mcp_path).unwrap();
    assert!(mcp_json.contains("swarmoo"));
    assert!(mcp_json.contains("mcp"));

    let args_joined = plan.args.join(" ");
    assert!(args_joined.contains("Task"), "native sub-agent tool must be disabled: {args_joined}");
    assert!(args_joined.contains("Edit"), "reviewer must deny write tools: {args_joined}");
    assert!(args_joined.contains("Write"), "reviewer must deny write tools: {args_joined}");
}

#[test]
fn codex_and_agy_bare_profiles_disable_native_multi_agent_and_set_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo"));
    let codex_src = tmp.path().join("codex-src");
    fs::create_dir_all(&codex_src).unwrap();
    fs::write(codex_src.join("auth.json"), "opaque").unwrap();
    fs::write(codex_src.join("AGENTS.md"), "user agents").unwrap();

    let codex_plan = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-x".into(),
        project_id: "proj-1".into(),
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        bare_profile: true,
        read_only: false,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: Some(codex_src),
        worktree_path: tmp.path().join("wt"),
        model: None,
    })
    .unwrap();

    let cenv = env_map(&codex_plan.env);
    let codex_home = cenv["CODEX_HOME"];
    assert_eq!(codex_home, paths.profile_dir("bot-x").to_str().unwrap());
    assert!(paths.profile_dir("bot-x").join("auth.json").exists());
    assert!(!paths.profile_dir("bot-x").join("AGENTS.md").exists());
    assert!(paths.profile_dir("bot-x").join("config.toml").is_file());

    let cargs = codex_plan.args.join(" ");
    for flag in [
        "--ignore-user-config",
        "--ignore-rules",
        "project_doc_max_bytes=0",
        "--disable multi_agent",
        "--disable plugins",
        "--disable skills",
        "--disable memories",
        "-s workspace-write",
    ] {
        assert!(cargs.contains(flag), "missing `{flag}` in: {cargs}");
    }

    let codex_ro = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-xr".into(),
        project_id: "proj-1".into(),
        engine: EngineKind::Codex,
        role: BotRole::Reviewer,
        bare_profile: true,
        read_only: true,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: tmp.path().join("wt"),
        model: None,
    })
    .unwrap();
    assert!(codex_ro.args.join(" ").contains("-s read-only"));

    let agy_plan = build_launch_plan(&ProfileSpec {
        paths,
        bot_id: "bot-a".into(),
        project_id: "proj-1".into(),
        engine: EngineKind::Agy,
        role: BotRole::Worker,
        bare_profile: true,
        read_only: false,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: tmp.path().join("wt"),
        model: None,
    })
    .unwrap();
    let aargs = agy_plan.args.join(" ");
    assert!(aargs.contains("--disable-swarm"));
    assert!(aargs.contains("--disable-extensions"));
    assert!(aargs.contains("--sandbox workspace-write"));
}

#[test]
fn tier2_engines_isolate_home_while_always_exporting_swarmoo_env() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo"));

    for (idx, engine) in [EngineKind::OpenCode, EngineKind::Pi, EngineKind::DshTui]
        .into_iter()
        .enumerate()
    {
        let bot_id = format!("t2-{idx}");
        let plan = build_launch_plan(&ProfileSpec {
            paths: paths.clone(),
            bot_id: bot_id.clone(),
            project_id: "proj-t2".into(),
            engine,
            role: BotRole::Worker,
            bare_profile: true,
            read_only: engine == EngineKind::OpenCode,
            mcp_enabled: false,
            swarmoo_exe: tmp.path().join("swarmoo"),
            real_path: OsString::from("/usr/bin:/bin"),
            shim_dir: Some(paths.shim_dir(&bot_id)),
            account_source_dir: None,
            worktree_path: tmp.path().join("wt"),
            model: None,
        })
        .unwrap();
        let env = env_map(&plan.env);
        assert_eq!(env.get("HOME"), Some(&paths.profile_dir(&bot_id).to_str().unwrap()));
        assert_eq!(env.get("SWARMOO_HOME"), Some(&paths.home().to_str().unwrap()));
        assert_eq!(env.get("SWARMOO_BOT_ID"), Some(&bot_id.as_str()));
        assert_eq!(env.get("SWARMOO_PROJECT_ID"), Some(&"proj-t2"));
        assert_eq!(env.get("SWARMOO_REAL_PATH"), Some(&"/usr/bin:/bin"));
        assert!(env["PATH"].starts_with(paths.shim_dir(&bot_id).to_str().unwrap()));
        if engine == EngineKind::OpenCode {
            assert!(env.get("OPENCODE_CONFIG_CONTENT").unwrap().contains("deny"));
        }
    }
}
