use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;

use swarmoo_cli_adapter::{ProfileSpec, build_launch_plan, is_bare_profile_default};
use swarmoo_core::{BotRole, EngineKind, SafetyMode, SwarmooPaths};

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
    assert!(!is_bare_profile_default(BotRole::Planner));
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
        safety_mode: SafetyMode::Tiered,
        bare_profile: true,
        read_only: true,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin:/bin"),
        shim_dir: Some(paths.shim_dir("bot-c")),
        account_source_dir: Some(src_auth),
        worktree_path: tmp.path().join("wt"),
        model: Some("claude-sonnet".into()),
        effort: None,
        hot_context: None,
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

    assert!(!plan.args.contains(&"--safe-mode".to_string()));
    assert!(plan.args.contains(&"--settings".to_string()));
    assert!(plan.args.contains(&"--strict-mcp-config".to_string()));
    assert!(plan.args.contains(&"--disable-slash-commands".to_string()));
    assert!(plan.args.contains(&"--no-chrome".to_string()));
    assert!(plan.capabilities.effective_mcp);
    assert!(plan.capabilities.native_hot_memory);
    let mcp_path = plan.mcp_config_path.as_ref().unwrap();
    let mcp_json = fs::read_to_string(mcp_path).unwrap();
    assert!(mcp_json.contains("swarmoo"));
    assert!(mcp_json.contains("mcp"));

    let args_joined = plan.args.join(" ");
    assert!(args_joined.contains("Task"), "native sub-agent tool must be disabled: {args_joined}");
    assert!(args_joined.contains("Skill"), "skills tool must be disabled: {args_joined}");
    for ro_tool in [
        "Read",
        "Glob",
        "Grep",
        "mcp__swarmoo__inbox_list",
        "mcp__swarmoo__inbox_ack",
        "mcp__swarmoo__chat_list",
        "mcp__swarmoo__task_review",
    ] {
        assert!(args_joined.contains(ro_tool), "reviewer missing {ro_tool}: {args_joined}");
    }
    for denied in [
        "Edit",
        "Write",
        "NotebookEdit",
        "Bash",
        "Task",
        "Skill",
        "mcp__swarmoo__bb_cas_set",
        "mcp__swarmoo__bot_spawn",
        "mcp__swarmoo__task_create",
        "mcp__swarmoo__task_submit_pow",
    ] {
        assert!(args_joined.contains(denied), "reviewer must deny {denied}: {args_joined}");
    }
    assert!(!plan.args.contains(&"--permission-mode".to_string()), "must not enter Plan Mode: {args_joined}");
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
        safety_mode: SafetyMode::Tiered,
        bare_profile: true,
        read_only: false,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: Some(codex_src),
        worktree_path: tmp.path().join("wt"),
        model: None,
        effort: None,
        hot_context: None,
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
        "project_doc_max_bytes=0",
        "--disable multi_agent",
        "--disable plugins",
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
        safety_mode: SafetyMode::Tiered,
        bare_profile: true,
        read_only: true,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: tmp.path().join("wt"),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    assert!(codex_ro.args.join(" ").contains("-s read-only"));

    let agy_plan = build_launch_plan(&ProfileSpec {
        paths,
        bot_id: "bot-a".into(),
        project_id: "proj-1".into(),
        engine: EngineKind::Agy,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Tiered,
        bare_profile: true,
        read_only: false,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: tmp.path().join("wt"),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    let aargs = agy_plan.args.join(" ");
    assert!(aargs.contains("--mode accept-edits"));
    assert!(aargs.contains("--disable-slash-commands"));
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
            safety_mode: SafetyMode::Tiered,
            bare_profile: true,
            read_only: engine == EngineKind::OpenCode,
            mcp_enabled: false,
            swarmoo_exe: tmp.path().join("swarmoo"),
            real_path: OsString::from("/usr/bin:/bin"),
            shim_dir: Some(paths.shim_dir(&bot_id)),
            account_source_dir: None,
            worktree_path: tmp.path().join("wt"),
            model: None,
            effort: None,
            hot_context: None,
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

#[test]
fn yolo_mode_injects_native_flags_hot_context_and_codex_mcp_while_keeping_reviewers_readonly() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo"));
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&wt).unwrap();

    // Claude YOLO worker gets --dangerously-skip-permissions + --append-system-prompt.
    let claude_yolo = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-cy".into(),
        project_id: "proj-y".into(),
        engine: EngineKind::ClaudeCode,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Yolo,
        bare_profile: false,
        read_only: false,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: None,
        effort: None,
        hot_context: Some("Role: Worker\nUse bb_get.".into()),
    })
    .unwrap();
    assert!(claude_yolo.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(claude_yolo.args.contains(&"--append-system-prompt".to_string()));
    assert!(claude_yolo.args.contains(&"--mcp-config".to_string()));

    // Claude read-only Reviewer stays read-only even under YOLO.
    let claude_ro = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-cr".into(),
        project_id: "proj-y".into(),
        engine: EngineKind::ClaudeCode,
        role: BotRole::Reviewer,
        safety_mode: SafetyMode::Yolo,
        bare_profile: true,
        read_only: true,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    assert!(!claude_ro.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(!claude_ro.args.contains(&"--permission-mode".to_string()));
    assert!(claude_ro.args.join(" ").contains("Read,Glob,Grep"));
    assert!(claude_ro.args.join(" ").contains("mcp__swarmoo__task_submit_pow"));

    // Codex YOLO worker gets --no-daemon, --dangerously-bypass-approvals-and-sandbox (no -s), MCP, and developer_instructions.
    let codex_yolo = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-xy".into(),
        project_id: "proj-y".into(),
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Yolo,
        bare_profile: false,
        read_only: false,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: None,
        effort: None,
        hot_context: Some("Role: Codex Worker".into()),
    })
    .unwrap();
    let x_joined = codex_yolo.args.join(" ");
    assert!(codex_yolo.args.contains(&"--no-daemon".to_string()));
    assert!(codex_yolo.args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
    assert!(!codex_yolo.args.contains(&"-s".to_string()), "YOLO codex must not pass conflicting -s: {x_joined}");
    assert!(x_joined.contains("mcp_servers.swarmoo.command="));
    assert!(x_joined.contains("mcp_servers.swarmoo.args=[\"mcp\"]"));
    assert!(x_joined.contains("developer_instructions=\"Role: Codex Worker\""));

    // Codex read-only Reviewer stays -s read-only even under YOLO.
    let codex_ro = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-xr-yolo".into(),
        project_id: "proj-y".into(),
        engine: EngineKind::Codex,
        role: BotRole::Reviewer,
        safety_mode: SafetyMode::Yolo,
        bare_profile: false,
        read_only: true,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    assert!(!codex_ro.args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
    assert!(codex_ro.args.join(" ").contains("-s read-only"));

    // Agy YOLO worker gets --dangerously-skip-permissions, --mode auto, and --settings trustedWorkspaces.
    let agy_yolo = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-ay".into(),
        project_id: "proj-y".into(),
        engine: EngineKind::Agy,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Yolo,
        bare_profile: false,
        read_only: false,
        mcp_enabled: false,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    assert!(agy_yolo.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(agy_yolo.args.join(" ").contains("--mode auto"));
    assert!(agy_yolo.args.contains(&"--settings".to_string()));
    let settings_file = paths.profile_dir("bot-ay").join("agy_settings.json");
    let settings_raw = fs::read_to_string(settings_file).unwrap();
    assert!(settings_raw.contains("trustedWorkspaces"));
}

#[test]
fn tiered_mode_wires_effort_claude_allowlist_safe_mode_and_agy_profile_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = SwarmooPaths::from_home(tmp.path().join("swarmoo"));
    let wt = tmp.path().join("wt");
    fs::create_dir_all(&wt).unwrap();

    // Claude Admin (bare_profile=false, tiered) still gets --safe-mode, --strict-mcp-config,
    // --allowedTools for Swarmoo, and --effort low.
    let claude = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-ca".into(),
        project_id: "proj-t".into(),
        engine: EngineKind::ClaudeCode,
        role: BotRole::Admin,
        safety_mode: SafetyMode::Tiered,
        bare_profile: false,
        read_only: false,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: Some("claude-haiku-4-5".into()),
        effort: Some("low".into()),
        hot_context: Some("Role: Admin".into()),
    })
    .unwrap();
    let cargs = claude.args.join(" ");
    assert!(!claude.args.contains(&"--safe-mode".to_string()), "must not pass --safe-mode (disables MCP): {cargs}");
    assert!(claude.args.contains(&"--disable-slash-commands".to_string()), "missing --disable-slash-commands: {cargs}");
    assert!(claude.args.contains(&"--settings".to_string()), "missing --settings: {cargs}");
    assert!(claude.args.contains(&"--strict-mcp-config".to_string()), "missing --strict-mcp-config: {cargs}");
    assert!(cargs.contains("--allowedTools mcp__swarmoo__*,Bash(swarmoo *)"), "missing allowlist: {cargs}");
    assert!(cargs.contains("Skill"), "missing Skill in --disallowedTools: {cargs}");
    assert!(cargs.contains("--effort low"), "missing --effort low: {cargs}");
    assert!(claude.capabilities.effective_mcp);
    assert!(claude.capabilities.native_hot_memory);
    let claude_settings = fs::read_to_string(paths.profile_dir("bot-ca").join("claude_settings.json")).unwrap();
    assert!(claude_settings.contains("\"disableAllHooks\": true"), "missing disableAllHooks: {claude_settings}");

    // Codex tiered gets -c model_reasoning_effort="low".
    let codex = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-ct".into(),
        project_id: "proj-t".into(),
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Tiered,
        bare_profile: false,
        read_only: false,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt.clone(),
        model: Some("gpt-5-mini".into()),
        effort: Some("low".into()),
        hot_context: None,
    })
    .unwrap();
    let xargs = codex.args.join(" ");
    assert!(xargs.contains(r#"model_reasoning_effort="low""#), "missing effort: {xargs}");
    assert!(
        xargs.contains(r#"mcp_servers.swarmoo.default_tools_approval_mode="approve""#),
        "missing Codex MCP auto-approval config: {xargs}"
    );

    // AGY tiered trusts and adds profile_dir so reading hot_context.md never prompts, plus --effort low.
    let agy = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-at".into(),
        project_id: "proj-t".into(),
        engine: EngineKind::Agy,
        role: BotRole::Worker,
        safety_mode: SafetyMode::Tiered,
        bare_profile: false,
        read_only: false,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: wt,
        model: Some("gemini-3.1-flash-lite".into()),
        effort: Some("low".into()),
        hot_context: None,
    })
    .unwrap();
    let aargs = agy.args.join(" ");
    let pdir = paths.profile_dir("bot-at");
    assert!(agy.args.contains(&"--settings".to_string()), "missing --settings: {aargs}");
    assert!(aargs.contains(&format!("--add-dir {}", pdir.display())), "missing --add-dir profile_dir: {aargs}");
    assert!(aargs.contains("--effort low"), "missing --effort low: {aargs}");
    let settings = fs::read_to_string(pdir.join("agy_settings.json")).unwrap();
    assert!(settings.contains(&pdir.to_string_lossy().into_owned()), "profile_dir not trusted: {settings}");
    assert!(settings.contains("\"command(swarmoo)\""), "missing AGY command(swarmoo) grant: {settings}");
    assert!(!agy.capabilities.effective_mcp, "agy 1.6.4 has no per-session --mcp-config");
    assert!(!agy.capabilities.native_hot_memory);
    assert!(codex.capabilities.effective_mcp);
    assert!(codex.capabilities.native_hot_memory);

    let agy_ro = build_launch_plan(&ProfileSpec {
        paths: paths.clone(),
        bot_id: "bot-ar".into(),
        project_id: "proj-t".into(),
        engine: EngineKind::Agy,
        role: BotRole::Reviewer,
        safety_mode: SafetyMode::Tiered,
        bare_profile: true,
        read_only: true,
        mcp_enabled: true,
        swarmoo_exe: tmp.path().join("swarmoo"),
        real_path: OsString::from("/usr/bin"),
        shim_dir: None,
        account_source_dir: None,
        worktree_path: tmp.path().join("wt"),
        model: None,
        effort: None,
        hot_context: None,
    })
    .unwrap();
    let ro_settings = fs::read_to_string(paths.profile_dir("bot-ar").join("agy_settings.json")).unwrap();
    assert!(ro_settings.contains("\"command(swarmoo bb get)\""), "{ro_settings}");
    assert!(ro_settings.contains("\"command(swarmoo task review)\""), "{ro_settings}");
    assert!(!ro_settings.contains("\"command(swarmoo)\""), "read-only AGY must scope commands: {ro_settings}");
    let _ = agy_ro;
}

#[test]
fn prompt_tracker_suppresses_dismissal_echo_and_detect_matched_distinguishes_boot_screen() {
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition, StateDetector};
    use swarmoo_core::BotState;
    use swarmoo_vt::Terminal;

    let claude_det = StateDetector::new(EngineKind::ClaudeCode);
    let codex_det = StateDetector::new(EngineKind::Codex);
    assert_eq!(claude_det.detect_matched("Loading...", &[]), None);
    assert_eq!(claude_det.detect_matched("? for shortcuts", &[]), Some(BotState::Idle));
    assert_eq!(codex_det.detect_matched("context 0% used", &[]), Some(BotState::Idle));
    assert_eq!(codex_det.detect_matched("100% context left", &[]), Some(BotState::Idle));

    let mut term = Terminal::new(80, 12, 50);
    term.feed(b"Auto mode couldn't check this action\r\n\xe2\x9d\xaf No\r\n  Yes\r\n");
    let mut tracker = PromptTracker::default();
    let opened = tracker.observe(BotState::WaitingHuman, &term);
    assert!(matches!(opened, PromptTransition::Opened { .. }));

    // Redraw while Open emits NoChange.
    assert_eq!(tracker.observe(BotState::WaitingHuman, &term), PromptTransition::NoChange);

    // Resolving when cursor is on No sends Down + Enter.
    let bytes = tracker.begin_resolve(&term, "", true);
    assert_eq!(bytes, b"\x1b[B\r");

    // 1-frame dismissal echo `❯ Yes` still in WaitingHuman must emit NoChange (0 phantom rows).
    term.feed(b"\x1b[2J\x1b[HAuto mode couldn't check this action\r\n  No\r\n\xe2\x9d\xaf Yes\r\n");
    assert_eq!(tracker.observe(BotState::WaitingHuman, &term), PromptTransition::NoChange);

    // Chained distinct modal while still WaitingHuman emits Opened immediately.
    term.feed(b"\x1b[2J\x1b[HFile access: hot_context.md\r\n> Yes\r\n  No\r\n");
    assert!(matches!(
        tracker.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("hot_context.md")
    ));

    // Leaving WaitingHuman emits Cleared.
    assert_eq!(tracker.observe(BotState::Idle, &term), PromptTransition::Cleared);
}
