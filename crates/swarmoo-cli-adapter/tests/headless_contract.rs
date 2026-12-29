use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use swarmoo_cli_adapter::{
    AdapterError, WorkerLaunchSpec, WorkerStreamEvent, build_worker_launch_plan,
    parse_stream_json_line,
};
use swarmoo_core::{EngineKind, SafetyMode, SwarmooPaths, WorkerRunRole};
use tempfile::TempDir;

fn mk_spec(
    dir: &TempDir,
    engine: EngineKind,
    role: WorkerRunRole,
    safety_mode: SafetyMode,
    read_only: bool,
    resume_session_id: Option<&str>,
    extra_read_dirs: Vec<PathBuf>,
) -> WorkerLaunchSpec {
    let home = dir.path().join("home");
    let wt = dir.path().join("wt-a");
    let shim = dir.path().join("shims");
    fs::create_dir_all(&wt).unwrap();
    fs::create_dir_all(&shim).unwrap();
    let paths = SwarmooPaths::from_home(&home);
    paths.ensure_dirs().unwrap();
    let hot_context_path = paths.profile_dir("run-1").join("hot_context.md");
    WorkerLaunchSpec {
        paths,
        run_id: "run-1".into(),
        task_id: "task-1".into(),
        project_id: "proj-1".into(),
        engine,
        role,
        safety_mode,
        read_only,
        bundle_hash: "sha256-deadbeef".into(),
        swarmoo_exe: PathBuf::from("/opt/swarmoo/bin/swarmoo"),
        real_path: OsString::from("/usr/bin:/bin"),
        shim_dir: Some(shim),
        worktree_path: wt,
        extra_read_dirs,
        model: Some("test-model".into()),
        effort: Some("low".into()),
        hot_context_path,
        hot_context_body: "# Role\nFollow TDD.".into(),
        prompt: "Implement slice".into(),
        resume_session_id: resume_session_id.map(str::to_owned),
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
        handoff_id: None,
        worker_token: None,
    }
}

fn env_val<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[test]
fn claude_headless_launch_matrix_enforces_headless_prompts_modes_and_resume() {
    let dir = TempDir::new().unwrap();
    let wt_b = dir.path().join("wt-b");
    fs::create_dir_all(&wt_b).unwrap();

    // Writable Tiered (Fresh)
    let tiered = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::ClaudeCode,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        None,
        vec![],
    ))
    .unwrap();
    assert_eq!(tiered.program, "claude");
    assert_eq!(
        tiered.args.get(tiered.args.len() - 2).map(String::as_str),
        Some("--"),
        "Claude must separate variadic --disallowedTools from prompt with `--`: {:?}",
        tiered.args
    );
    assert!(tiered.args.windows(2).any(|w| w == ["--permission-prompts", "none"]));
    assert!(tiered.args.windows(2).any(|w| w == ["--permission-mode", "acceptEdits"]));
    assert!(tiered.args.contains(&"--append-system-prompt-file".to_string()));
    assert!(!tiered.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(!tiered.args.contains(&"--resume".to_string()));
    assert_eq!(env_val(&tiered.env, "SWARMOO_RUN_ID"), Some("run-1"));
    assert_eq!(env_val(&tiered.env, "SWARMOO_TASK_ID"), Some("task-1"));
    assert_eq!(env_val(&tiered.env, "SWARMOO_BUNDLE_HASH"), Some("sha256-deadbeef"));
    assert!(env_val(&tiered.env, "PATH").unwrap().contains("shims"));

    // Writable Yolo (Resume)
    let yolo = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::ClaudeCode,
        WorkerRunRole::Implementer,
        SafetyMode::Yolo,
        false,
        Some("claude-sid-42"),
        vec![],
    ))
    .unwrap();
    assert!(yolo.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(yolo.args.windows(2).any(|w| w == ["--resume", "claude-sid-42"]));
    assert!(yolo.args.windows(2).any(|w| w == ["--permission-prompts", "none"]));
    let yolo_allowed = yolo
        .args
        .windows(2)
        .find(|w| w[0] == "--allowedTools")
        .map(|w| w[1].as_str())
        .expect("missing --allowedTools for Claude Yolo");
    assert_eq!(yolo_allowed, "Read,Edit,Write,Glob,Grep,Bash,mcp__swarmoo__*");

    // Read-only RaceFinalReviewer with extra_read_dir wt-b
    let rev = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::ClaudeCode,
        WorkerRunRole::FinalReviewer,
        SafetyMode::Yolo,
        true,
        None,
        vec![wt_b.clone()],
    ))
    .unwrap();
    assert!(!rev.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(rev.args.windows(2).any(|w| w == ["--add-dir", wt_b.to_str().unwrap()]));
    let joined = rev.args.join(" ");
    assert!(joined.contains("mcp__swarmoo__skill_list"));
    assert!(joined.contains("mcp__swarmoo__skill_read"));
    assert!(joined.contains("mcp__swarmoo__project_list"));
    assert!(joined.contains("mcp__swarmoo__task_submit_pow"));
    assert!(!env_val(&rev.env, "PATH").unwrap().contains("shims"));
}

#[test]
fn codex_headless_launch_matrix_places_all_flags_strictly_before_resume() {
    let dir = TempDir::new().unwrap();
    let wt_b = dir.path().join("wt-b");
    fs::create_dir_all(&wt_b).unwrap();

    // Fresh writable Tiered includes --no-subagents, --no-read-memories, and approval_policy="never"
    let tiered_fresh = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Codex,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        None,
        vec![],
    ))
    .unwrap();
    assert!(tiered_fresh.args.contains(&"--no-subagents".to_string()));
    assert!(tiered_fresh.args.contains(&"--no-read-memories".to_string()));
    assert!(tiered_fresh.args.contains(&"approval_policy=\"never\"".to_string()));

    // Resume writable Tiered omits --no-subagents / --no-read-memories (rejected by codex 0.180.0 resume)
    let tiered_resume = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Codex,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        Some("thr-999"),
        vec![],
    ))
    .unwrap();
    assert_eq!(tiered_resume.program, "codex");
    assert_eq!(tiered_resume.args[0], "exec");
    assert!(!tiered_resume.args.contains(&"--no-subagents".to_string()));
    assert!(!tiered_resume.args.contains(&"--no-read-memories".to_string()));
    let resume_pos = tiered_resume
        .args
        .iter()
        .position(|a| a == "resume")
        .expect("resume subcommand present");
    for flag in [
        "--json",
        "--skip-git-repo-check",
        "--ignore-rules",
        "-C",
        "-s",
        "--effort",
        "-m",
    ] {
        let pos = tiered_resume
            .args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("missing flag {flag}"));
        assert!(pos < resume_pos, "{flag} (pos {pos}) must precede resume (pos {resume_pos})");
    }
    assert!(tiered_resume.args.contains(&"approval_policy=\"never\"".to_string()));
    assert_eq!(&tiered_resume.args[resume_pos..], &["resume", "thr-999", "Implement slice"]);
    assert!(tiered_resume.args.join(" ").contains("SWARMOO_BUNDLE_HASH=\"sha256-deadbeef\""));

    // Read-only RaceFinalReviewer with --add-dir before resume
    let race_rev = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Codex,
        WorkerRunRole::FinalReviewer,
        SafetyMode::Yolo,
        true,
        Some("thr-rev"),
        vec![wt_b.clone()],
    ))
    .unwrap();
    let rev_resume = race_rev.args.iter().position(|a| a == "resume").unwrap();
    let add_dir_pos = race_rev.args.iter().position(|a| a == "--add-dir").unwrap();
    assert!(add_dir_pos < rev_resume);
    assert_eq!(race_rev.args[add_dir_pos + 1], wt_b.to_string_lossy());
    assert!(race_rev.args.windows(2).any(|w| w == ["-s", "read-only"]));
    assert!(!race_rev.args.contains(&"--dangerously-bypass-approvals-and-sandbox".to_string()));
}

#[test]
fn agy_headless_launch_matrix_uses_auto_for_tiered_and_plan_without_sandbox_for_reviewer() {
    let dir = TempDir::new().unwrap();
    let wt_b = dir.path().join("wt-b");
    fs::create_dir_all(&wt_b).unwrap();

    // Writable Tiered uses --mode auto (never --mode accept-edits)
    let tiered = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Agy,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        None,
        vec![],
    ))
    .unwrap();
    assert_eq!(tiered.program, "agy");
    assert_eq!(
        tiered.args.get(tiered.args.len() - 2).map(String::as_str),
        Some("-p"),
        "AGY must attach prompt directly to trailing -p: {:?}",
        tiered.args
    );
    assert!(tiered.args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
    assert!(tiered.args.windows(2).any(|w| w == ["--mode", "auto"]));
    assert!(!tiered.args.contains(&"accept-edits".to_string()));
    let w_settings = fs::read_to_string(tiered.profile_dir.join("agy_settings.json")).unwrap();
    assert!(w_settings.contains("\"command(swarmoo)\""));
    let fresh_prompt = tiered.args.last().unwrap();
    assert!(fresh_prompt.contains("# Role\nFollow TDD."), "fresh AGY prompt must include hot_context_body");
    assert!(
        fresh_prompt.contains("Use swarmoo CLI (no MCP):")
            && fresh_prompt.contains("swarmoo task pow --task task-1"),
        "fresh writable AGY prompt must include writable swarmoo CLI hint"
    );
    assert!(fresh_prompt.contains("Implement slice"));

    // Fresh read-only AGY Reviewer gets read-only review CLI flags and never bb set / task pow
    let fresh_rev = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Agy,
        WorkerRunRole::FinalReviewer,
        SafetyMode::Yolo,
        true,
        None,
        vec![wt_b.clone()],
    ))
    .unwrap();
    let fresh_rev_prompt = fresh_rev.args.last().unwrap();
    assert!(
        fresh_rev_prompt.contains("swarmoo task review --task task-1 --summary")
            && !fresh_rev_prompt.contains("bb get/set")
            && !fresh_rev_prompt.contains("task pow"),
        "fresh read-only AGY prompt must only expose read-only review CLI commands: {fresh_rev_prompt}"
    );

    // Read-only RaceFinalReviewer uses --mode plan WITHOUT --sandbox + scoped allowlist
    let rev = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::Agy,
        WorkerRunRole::FinalReviewer,
        SafetyMode::Yolo,
        true,
        Some("conv-7"),
        vec![wt_b.clone()],
    ))
    .unwrap();
    assert!(rev.args.windows(2).any(|w| w == ["--mode", "plan"]));
    assert!(!rev.args.contains(&"--sandbox".to_string()));
    assert!(!rev.args.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(rev.args.windows(2).any(|w| w == ["--conversation", "conv-7"]));
    assert!(rev.args.windows(2).any(|w| w == ["--add-dir", wt_b.to_str().unwrap()]));
    assert_eq!(
        rev.args.last().map(String::as_str),
        Some("Implement slice"),
        "resumed AGY prompt must not duplicate hot_context_body"
    );
    let ro_settings = fs::read_to_string(rev.profile_dir.join("agy_settings.json")).unwrap();
    assert!(!ro_settings.contains("\"command(swarmoo)\""), "unscoped command(swarmoo) forbidden for read-only AGY");
    assert!(
        !ro_settings.contains("\"command(/opt/swarmoo/bin/swarmoo)\""),
        "unscoped absolute swarmoo_exe forbidden for read-only AGY"
    );
    for allowed in [
        "command(swarmoo skill list)",
        "command(swarmoo skill read)",
        "command(swarmoo project list)",
        "command(swarmoo task review)",
        "command(swarmoo bb get)",
        "command(swarmoo bb list)",
        "command(git status)",
        "command(git diff)",
        "command(/opt/swarmoo/bin/swarmoo skill list)",
        "command(/opt/swarmoo/bin/swarmoo skill read)",
        "command(/opt/swarmoo/bin/swarmoo project list)",
        "command(/opt/swarmoo/bin/swarmoo task review)",
        "command(/opt/swarmoo/bin/swarmoo bb get)",
        "command(/opt/swarmoo/bin/swarmoo bb list)",
    ] {
        assert!(ro_settings.contains(allowed), "missing {allowed} in {ro_settings}");
    }
    assert!(ro_settings.contains(&wt_b.to_string_lossy().into_owned()));

    // Tier-2 engine returns UnsupportedHeadlessEngine cleanly.
    let err = build_worker_launch_plan(&mk_spec(
        &dir,
        EngineKind::OpenCode,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        None,
        vec![],
    ))
    .unwrap_err();
    assert!(matches!(err, AdapterError::UnsupportedHeadlessEngine(EngineKind::OpenCode)));
}

#[test]
fn stream_json_normalizer_parses_claude_codex_agy_and_non_json_lines() {
    // Claude fixtures
    assert_eq!(
        parse_stream_json_line(
            EngineKind::ClaudeCode,
            r#"{"type":"system","subtype":"init","session_id":"c-1"}"#,
        ),
        vec![WorkerStreamEvent::SessionStarted {
            cli_session_id: "c-1".into()
        }]
    );
    let claude_asst = parse_stream_json_line(
        EngineKind::ClaudeCode,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#,
    );
    assert_eq!(claude_asst.len(), 2);
    assert!(matches!(&claude_asst[0], WorkerStreamEvent::TextDelta { text } if text == "hi"));
    assert!(matches!(&claude_asst[1], WorkerStreamEvent::ToolCall { tool, .. } if tool == "Bash"));

    let claude_res = parse_stream_json_line(
        EngineKind::ClaudeCode,
        r#"{"type":"result","is_error":true,"session_id":"c-1","usage":{"input_tokens":12,"output_tokens":3},"result":"rate limit exceeded"}"#,
    );
    assert!(claude_res.iter().any(|e| matches!(e, WorkerStreamEvent::TokenUsage { input_tokens: 12, output_tokens: 3 })));
    assert!(claude_res.iter().any(|e| matches!(e, WorkerStreamEvent::RateLimited { .. })));
    assert!(claude_res.iter().any(|e| matches!(e, WorkerStreamEvent::TurnCompleted { is_error: true, .. })));

    // Codex fixtures
    assert_eq!(
        parse_stream_json_line(
            EngineKind::Codex,
            r#"{"type":"thread.started","thread_id":"thr-1"}"#,
        ),
        vec![WorkerStreamEvent::SessionStarted {
            cli_session_id: "thr-1".into()
        }]
    );
    let codex_msg = parse_stream_json_line(
        EngineKind::Codex,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#,
    );
    assert_eq!(
        codex_msg,
        vec![WorkerStreamEvent::TextDelta { text: "done".into() }]
    );
    let codex_cmd = parse_stream_json_line(
        EngineKind::Codex,
        r#"{"type":"item.completed","item":{"type":"command_execution","command":"ls","exit_code":1,"aggregated_output":"boom"}}"#,
    );
    assert!(matches!(&codex_cmd[0], WorkerStreamEvent::ToolResult { tool, is_error: true, .. } if tool == "shell"));
    let codex_done = parse_stream_json_line(
        EngineKind::Codex,
        r#"{"type":"turn.completed","usage":{"input_tokens":50,"output_tokens":25}}"#,
    );
    assert_eq!(codex_done.len(), 2);
    assert!(matches!(&codex_done[0], WorkerStreamEvent::TokenUsage { input_tokens: 50, output_tokens: 25 }));
    assert!(matches!(&codex_done[1], WorkerStreamEvent::TurnCompleted { is_error: false, .. }));

    // AGY 1.6.4 live `event` fixtures + legacy `type` + non-JSON banner
    assert_eq!(
        parse_stream_json_line(
            EngineKind::Agy,
            r#"{"event":"init","conversation_id":"agy-live-1","init":{}}"#,
        ),
        vec![WorkerStreamEvent::SessionStarted {
            cli_session_id: "agy-live-1".into()
        }]
    );
    let agy_step = parse_stream_json_line(
        EngineKind::Agy,
        r#"{"event":"step_update","step_update":{"conversation_id":"agy-live-1","step_type":"agent_response","text_delta":"OK","usage":{"input_tokens":100,"output_tokens":2}}}"#,
    );
    assert!(agy_step.iter().any(|e| matches!(e, WorkerStreamEvent::SessionStarted { cli_session_id } if cli_session_id == "agy-live-1")));
    assert!(agy_step.iter().any(|e| matches!(e, WorkerStreamEvent::TextDelta { text } if text == "OK")));
    assert!(agy_step.iter().any(|e| matches!(e, WorkerStreamEvent::TokenUsage { input_tokens: 100, output_tokens: 2 })));
    let agy_res = parse_stream_json_line(
        EngineKind::Agy,
        r#"{"event":"result","result":{"conversation_id":"agy-live-1","status":"SUCCESS","response":"OK\n","usage":{"input_tokens":100,"output_tokens":2}}}"#,
    );
    assert!(agy_res.iter().any(|e| matches!(e, WorkerStreamEvent::TurnCompleted { is_error: false, summary } if summary.trim() == "OK")));
    let agy_err = parse_stream_json_line(
        EngineKind::Agy,
        r#"{"event":"result","result":{"conversation_id":"agy-live-1","status":"ERROR","error":"rate limit exceeded"}}"#,
    );
    assert!(agy_err.iter().any(|e| matches!(e, WorkerStreamEvent::RateLimited { .. })));
    assert!(agy_err.iter().any(|e| matches!(e, WorkerStreamEvent::TurnCompleted { is_error: true, .. })));
    assert_eq!(
        parse_stream_json_line(
            EngineKind::Agy,
            r#"{"type":"init","conversation_id":"agy-42"}"#,
        ),
        vec![WorkerStreamEvent::SessionStarted {
            cli_session_id: "agy-42".into()
        }]
    );
    assert_eq!(
        parse_stream_json_line(EngineKind::Agy, "loading banner..."),
        vec![WorkerStreamEvent::RawLine {
            line: "loading banner...".into()
        }]
    );
    assert!(parse_stream_json_line(EngineKind::Codex, "   ").is_empty());
}

#[test]
fn worker_token_and_orchestration_env_stay_out_of_args_and_settings_and_forward_via_codex_env_vars() {
    let dir = TempDir::new().unwrap();
    let secret = "deadbeef0123456789abcdefdeadbeef0123456789abcdefdeadbeef01234567";

    for engine in [EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy] {
        let mut spec = mk_spec(
            &dir,
            engine,
            WorkerRunRole::SpecAuditor,
            SafetyMode::Tiered,
            true,
            None,
            vec![],
        );
        spec.orchestration_run_id = Some("orch-42".into());
        spec.milestone_id = Some("ms-2".into());
        spec.generation = Some(3);
        spec.handoff_id = Some("ho-9".into());
        spec.worker_token = Some(secret.into());

        let plan = build_worker_launch_plan(&spec).unwrap();
        assert_eq!(env_val(&plan.env, "SWARMOO_ORCHESTRATION_ID"), Some("orch-42"));
        assert_eq!(env_val(&plan.env, "SWARMOO_MILESTONE_ID"), Some("ms-2"));
        assert_eq!(env_val(&plan.env, "SWARMOO_GENERATION"), Some("3"));
        assert_eq!(env_val(&plan.env, "SWARMOO_HANDOFF_ID"), Some("ho-9"));
        assert_eq!(env_val(&plan.env, "SWARMOO_WORKER_TOKEN"), Some(secret));

        // Token value must NEVER appear in command args or any file under profile_dir / hot_context.
        assert!(
            plan.args.iter().all(|a| !a.contains(secret)),
            "{engine:?} args leaked SWARMOO_WORKER_TOKEN: {:?}",
            plan.args
        );
        let hot_body = fs::read_to_string(&spec.hot_context_path).unwrap();
        assert!(!hot_body.contains(secret), "{engine:?} hot_context leaked token");
        for entry in fs::read_dir(&plan.profile_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let body = fs::read_to_string(&path).unwrap();
                assert!(
                    !body.contains(secret),
                    "{engine:?} profile file {} leaked token",
                    path.display()
                );
            }
        }

        if engine == EngineKind::Codex {
            assert!(
                plan.args
                    .windows(2)
                    .any(|w| w == ["-c", "mcp_servers.swarmoo.env_vars=[\"SWARMOO_WORKER_TOKEN\"]"]),
                "Codex must forward SWARMOO_WORKER_TOKEN by env-var name: {:?}",
                plan.args
            );
            let joined = plan.args.join(" ");
            assert!(joined.contains("SWARMOO_ORCHESTRATION_ID=\"orch-42\""));
            assert!(joined.contains("SWARMOO_MILESTONE_ID=\"ms-2\""));
            assert!(joined.contains("SWARMOO_GENERATION=\"3\""));
            assert!(joined.contains("SWARMOO_HANDOFF_ID=\"ho-9\""));
        }
    }

    // Absent/whitespace token must NOT emit env var or Codex env_vars passthrough.
    let mut no_tok = mk_spec(
        &dir,
        EngineKind::Codex,
        WorkerRunRole::Implementer,
        SafetyMode::Tiered,
        false,
        None,
        vec![],
    );
    no_tok.worker_token = Some("   ".into());
    let no_tok_plan = build_worker_launch_plan(&no_tok).unwrap();
    assert_eq!(env_val(&no_tok_plan.env, "SWARMOO_WORKER_TOKEN"), None);
    assert!(
        no_tok_plan
            .args
            .iter()
            .all(|a| !a.contains("mcp_servers.swarmoo.env_vars")),
        "Codex must not emit env_vars when worker_token is absent/blank: {:?}",
        no_tok_plan.args
    );
}

fn flag_csv<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].split(',').collect())
        .unwrap_or_default()
}

#[test]
fn read_only_worker_allowlists_drop_inbox_ack_scope_claude_tools_and_enable_agy_orchestrate() {
    let dir = TempDir::new().unwrap();
    let human_only = [
        "mcp__swarmoo__inbox_ack",
        "mcp__swarmoo__orchestration_start",
        "mcp__swarmoo__orchestration_control",
        "mcp__swarmoo__orchestration_pause",
        "mcp__swarmoo__orchestration_resume",
        "mcp__swarmoo__orchestration_cancel",
        "mcp__swarmoo__orchestration_rotate",
        "mcp__swarmoo__orchestration_approve_plan",
        "mcp__swarmoo__orchestration_approve_ratchet",
        "mcp__swarmoo__orchestration_adjudicate_finding",
    ];
    let common_orch = [
        "mcp__swarmoo__orchestration_list",
        "mcp__swarmoo__orchestration_status",
        "mcp__swarmoo__orchestration_handoff_get",
        "mcp__swarmoo__swarm_bus_read",
    ];

    let roles = [
        WorkerRunRole::Planner,
        WorkerRunRole::SpecAuditor,
        WorkerRunRole::AdversarialAuditor,
        WorkerRunRole::Challenger,
        WorkerRunRole::HandoffDistiller,
        WorkerRunRole::SpecialistReviewer,
        WorkerRunRole::FinalReviewer,
    ];
    for role in roles {
        let plan = build_worker_launch_plan(&mk_spec(
            &dir,
            EngineKind::ClaudeCode,
            role,
            SafetyMode::Tiered,
            true,
            None,
            vec![],
        ))
        .unwrap();
        let allowed = flag_csv(&plan.args, "--allowedTools");
        let disallowed = flag_csv(&plan.args, "--disallowedTools");
        for t in human_only {
            assert!(!allowed.contains(&t), "{role:?} must not allow {t}");
            assert!(disallowed.contains(&t), "{role:?} must explicitly disallow {t}");
        }
        for t in common_orch {
            assert!(allowed.contains(&t), "{role:?} must allow {t}");
        }
        match role {
            WorkerRunRole::Planner => {
                assert!(allowed.contains(&"mcp__swarmoo__orchestration_propose_plan"));
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_audit_submit"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_post"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_ack"));
            }
            WorkerRunRole::SpecAuditor
            | WorkerRunRole::AdversarialAuditor
            | WorkerRunRole::Challenger => {
                assert!(allowed.contains(&"mcp__swarmoo__orchestration_audit_submit"));
                assert!(allowed.contains(&"mcp__swarmoo__swarm_bus_post"));
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_propose_plan"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_ack"));
            }
            WorkerRunRole::HandoffDistiller => {
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_propose_plan"));
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_audit_submit"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_post"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_ack"));
            }
            WorkerRunRole::SpecialistReviewer | WorkerRunRole::FinalReviewer => {
                assert!(allowed.contains(&"mcp__swarmoo__swarm_bus_post"));
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_propose_plan"));
                assert!(disallowed.contains(&"mcp__swarmoo__orchestration_audit_submit"));
                assert!(disallowed.contains(&"mcp__swarmoo__swarm_bus_ack"));
            }
            _ => unreachable!(),
        }
    }

    // Headless read-only AGY settings + cli_hint
    let mut agy_spec = mk_spec(
        &dir,
        EngineKind::Agy,
        WorkerRunRole::SpecAuditor,
        SafetyMode::Yolo,
        true,
        None,
        vec![],
    );
    agy_spec.orchestration_run_id = Some("orch-99".into());
    let agy_plan = build_worker_launch_plan(&agy_spec).unwrap();
    let settings = fs::read_to_string(agy_plan.profile_dir.join("agy_settings.json")).unwrap();
    assert!(!settings.contains("inbox ack"), "RO AGY must drop inbox ack: {settings}");
    for sub in [
        "orchestrate list",
        "orchestrate show",
        "orchestrate handoff",
        "orchestrate propose-plan",
        "orchestrate audit",
        "orchestrate bus post",
        "orchestrate bus read",
        "orchestrate bus ack",
    ] {
        assert!(
            settings.contains(&format!("command(swarmoo {sub})")),
            "missing swarmoo {sub} in {settings}"
        );
        assert!(
            settings.contains(&format!("command(/opt/swarmoo/bin/swarmoo {sub})")),
            "missing absolute {sub} in {settings}"
        );
    }
    for forbidden in [
        "orchestrate start",
        "orchestrate pause",
        "orchestrate resume",
        "orchestrate cancel",
        "orchestrate rotate",
        "orchestrate approve-plan",
        "orchestrate approve-ratchet",
        "orchestrate adjudicate",
        "command(swarmoo goal",
    ] {
        assert!(!settings.contains(forbidden), "RO AGY must forbid {forbidden}: {settings}");
    }
    let prompt = agy_plan.args.last().unwrap();
    for hint in [
        "swarmoo orchestrate list",
        "swarmoo orchestrate show orch-99",
        "swarmoo orchestrate handoff orch-99",
        "swarmoo orchestrate propose-plan orch-99",
        "swarmoo orchestrate audit orch-99",
        "swarmoo orchestrate bus post",
    ] {
        assert!(prompt.contains(hint), "AGY RO cli_hint missing {hint}: {prompt}");
    }
    assert!(!prompt.contains("inbox ack"), "AGY RO cli_hint must not suggest inbox ack");
}
