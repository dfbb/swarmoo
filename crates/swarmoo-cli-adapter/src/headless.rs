use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use swarmoo_core::{EngineKind, SafetyMode, SwarmooPaths, WorkerRunRole};

use crate::profile::{
    AdapterError, is_concrete_effort, is_concrete_model, toml_quote, write_agy_settings,
    write_claude_settings, write_mcp_config,
};

const CLAUDE_RO_BASE_TOOLS: &str = "Read,Glob,Grep,mcp__swarmoo__bb_get,mcp__swarmoo__bb_search,mcp__swarmoo__inbox_send,mcp__swarmoo__inbox_list,mcp__swarmoo__chat_post,mcp__swarmoo__chat_list,mcp__swarmoo__bot_list,mcp__swarmoo__project_list,mcp__swarmoo__task_list,mcp__swarmoo__task_review,mcp__swarmoo__skill_list,mcp__swarmoo__skill_read,mcp__swarmoo__orchestration_list,mcp__swarmoo__orchestration_status,mcp__swarmoo__orchestration_handoff_get,mcp__swarmoo__swarm_bus_read";
const CLAUDE_RO_BASE_DISALLOWED_TOOLS: &str = "Edit,Write,NotebookEdit,Bash,Task,Skill,mcp__swarmoo__bb_cas_set,mcp__swarmoo__bot_spawn,mcp__swarmoo__task_create,mcp__swarmoo__task_submit_pow,mcp__swarmoo__inbox_ack,mcp__swarmoo__orchestration_start,mcp__swarmoo__orchestration_control,mcp__swarmoo__orchestration_pause,mcp__swarmoo__orchestration_resume,mcp__swarmoo__orchestration_cancel,mcp__swarmoo__orchestration_rotate,mcp__swarmoo__orchestration_approve_plan,mcp__swarmoo__orchestration_approve_ratchet,mcp__swarmoo__orchestration_adjudicate_finding";
const CLAUDE_TIERED_ALLOWED_TOOLS: &str = "Read,Edit,Write,Glob,Grep,Bash,mcp__swarmoo__*";
const CLAUDE_YOLO_ALLOWED_TOOLS: &str = CLAUDE_TIERED_ALLOWED_TOOLS;

fn claude_ro_tools_for_role(role: WorkerRunRole) -> (String, String) {
    let (extra_allow, extra_deny) = match role {
        WorkerRunRole::Planner => (
            "mcp__swarmoo__orchestration_propose_plan",
            "mcp__swarmoo__orchestration_audit_submit,mcp__swarmoo__swarm_bus_post,mcp__swarmoo__swarm_bus_ack",
        ),
        WorkerRunRole::SpecAuditor
        | WorkerRunRole::AdversarialAuditor
        | WorkerRunRole::Challenger => (
            "mcp__swarmoo__orchestration_audit_submit,mcp__swarmoo__swarm_bus_post",
            "mcp__swarmoo__orchestration_propose_plan,mcp__swarmoo__swarm_bus_ack",
        ),
        WorkerRunRole::HandoffDistiller => (
            "",
            "mcp__swarmoo__orchestration_propose_plan,mcp__swarmoo__orchestration_audit_submit,mcp__swarmoo__swarm_bus_post,mcp__swarmoo__swarm_bus_ack",
        ),
        _ => (
            "mcp__swarmoo__swarm_bus_post",
            "mcp__swarmoo__orchestration_propose_plan,mcp__swarmoo__orchestration_audit_submit,mcp__swarmoo__swarm_bus_ack",
        ),
    };
    let allowed = if extra_allow.is_empty() {
        CLAUDE_RO_BASE_TOOLS.to_string()
    } else {
        format!("{CLAUDE_RO_BASE_TOOLS},{extra_allow}")
    };
    let disallowed = format!("{CLAUDE_RO_BASE_DISALLOWED_TOOLS},{extra_deny}");
    (allowed, disallowed)
}

#[derive(Debug, Clone)]
pub struct WorkerLaunchSpec {
    pub paths: SwarmooPaths,
    pub run_id: String,
    pub task_id: String,
    pub project_id: String,
    pub engine: EngineKind,
    pub role: WorkerRunRole,
    pub safety_mode: SafetyMode,
    pub read_only: bool,
    pub bundle_hash: String,
    pub swarmoo_exe: PathBuf,
    pub real_path: OsString,
    pub shim_dir: Option<PathBuf>,
    pub worktree_path: PathBuf,
    pub extra_read_dirs: Vec<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub hot_context_path: PathBuf,
    pub hot_context_body: String,
    pub prompt: String,
    pub resume_session_id: Option<String>,
    pub orchestration_run_id: Option<String>,
    pub milestone_id: Option<String>,
    pub generation: Option<u32>,
    pub handoff_id: Option<String>,
    pub worker_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub profile_dir: PathBuf,
    pub mcp_config_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerStreamEvent {
    SessionStarted {
        cli_session_id: String,
    },
    TextDelta {
        text: String,
    },
    ToolCall {
        tool: String,
        summary: String,
    },
    ToolResult {
        tool: String,
        is_error: bool,
        summary: String,
    },
    TokenUsage {
        input_tokens: u64,
        output_tokens: u64,
    },
    RateLimited {
        resets_at_epoch_secs: Option<i64>,
        detail: String,
    },
    TurnCompleted {
        is_error: bool,
        summary: String,
    },
    RawLine {
        line: String,
    },
}

pub fn build_worker_launch_plan(spec: &WorkerLaunchSpec) -> Result<WorkerLaunchPlan, AdapterError> {
    if !spec.engine.is_tier1() {
        return Err(AdapterError::UnsupportedHeadlessEngine(spec.engine));
    }

    let profile_dir = spec.paths.profile_dir(&spec.run_id);
    fs::create_dir_all(&profile_dir)?;
    if let Some(parent) = spec.hot_context_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !spec.hot_context_body.is_empty() || !spec.hot_context_path.exists() {
        fs::write(&spec.hot_context_path, &spec.hot_context_body)?;
    }

    let real_path_str = spec.real_path.to_string_lossy().into_owned();
    let mut path_entries: Vec<PathBuf> = Vec::new();
    if !spec.read_only
        && let Some(dir) = &spec.shim_dir
    {
        path_entries.push(dir.clone());
    }
    if let Some(exe_dir) = spec.swarmoo_exe.parent()
        && !exe_dir.as_os_str().is_empty()
    {
        path_entries.push(exe_dir.to_path_buf());
    }
    path_entries.extend(std::env::split_paths(&spec.real_path));
    let child_path = std::env::join_paths(path_entries)
        .unwrap_or_else(|_| spec.real_path.clone())
        .to_string_lossy()
        .into_owned();

    let mut env = vec![
        (
            "SWARMOO_HOME".to_string(),
            spec.paths.home().to_string_lossy().into_owned(),
        ),
        ("SWARMOO_PROJECT_ID".to_string(), spec.project_id.clone()),
        ("SWARMOO_TASK_ID".to_string(), spec.task_id.clone()),
        ("SWARMOO_RUN_ID".to_string(), spec.run_id.clone()),
        ("SWARMOO_BOT_ID".to_string(), spec.run_id.clone()),
        ("SWARMOO_BUNDLE_HASH".to_string(), spec.bundle_hash.clone()),
        (
            "SWARMOO_HOT_CONTEXT".to_string(),
            spec.hot_context_path.to_string_lossy().into_owned(),
        ),
        ("SWARMOO_REAL_PATH".to_string(), real_path_str),
        ("PATH".to_string(), child_path),
    ];
    let orch_id = spec
        .orchestration_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let milestone_id = spec
        .milestone_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let handoff_id = spec
        .handoff_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let worker_token = spec
        .worker_token
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    if let Some(id) = orch_id {
        env.push(("SWARMOO_ORCHESTRATION_ID".to_string(), id.to_string()));
    }
    if let Some(id) = milestone_id {
        env.push(("SWARMOO_MILESTONE_ID".to_string(), id.to_string()));
    }
    if let Some(generation) = spec.generation {
        env.push(("SWARMOO_GENERATION".to_string(), generation.to_string()));
    }
    if let Some(id) = handoff_id {
        env.push(("SWARMOO_HANDOFF_ID".to_string(), id.to_string()));
    }
    if let Some(tok) = worker_token {
        env.push(("SWARMOO_WORKER_TOKEN".to_string(), tok.to_string()));
    }

    let model = is_concrete_model(spec.model.as_deref());
    let effort = is_concrete_effort(spec.effort.as_deref());
    let mut args = Vec::new();
    let mut mcp_config_path = None;

    let program = match spec.engine {
        EngineKind::ClaudeCode => {
            let settings_path = write_claude_settings(&profile_dir)?;
            let mcp_path = write_mcp_config(&profile_dir, true, &spec.swarmoo_exe)?;
            mcp_config_path = Some(mcp_path.clone());
            env.push(("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into()));
            env.push(("CLAUDE_CODE_DISABLE_FILE_MENTIONS".into(), "1".into()));

            args.extend(
                [
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--permission-prompts",
                    "none",
                    "--append-system-prompt-file",
                ]
                .into_iter()
                .map(String::from),
            );
            args.push(spec.hot_context_path.to_string_lossy().into_owned());
            args.push("--settings".into());
            args.push(settings_path.to_string_lossy().into_owned());
            args.push("--disable-slash-commands".into());
            args.push("--strict-mcp-config".into());
            args.push("--mcp-config".into());
            args.push(mcp_path.to_string_lossy().into_owned());
            args.push("--no-chrome".into());
            for dir in &spec.extra_read_dirs {
                args.push("--add-dir".into());
                args.push(dir.to_string_lossy().into_owned());
            }
            if let Some(sid) = spec.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
                args.push("--resume".into());
                args.push(sid.to_string());
            }
            if let Some(m) = model {
                args.push("--model".into());
                args.push(m.to_string());
            }
            if let Some(e) = effort {
                args.push("--effort".into());
                args.push(e.to_string());
            }
            if spec.read_only {
                let (allowed, disallowed) = claude_ro_tools_for_role(spec.role);
                args.push("--allowedTools".into());
                args.push(allowed);
                args.push("--disallowedTools".into());
                args.push(disallowed);
            } else if spec.safety_mode == SafetyMode::Yolo {
                args.push("--dangerously-skip-permissions".into());
                args.push("--allowedTools".into());
                args.push(CLAUDE_YOLO_ALLOWED_TOOLS.into());
                args.push("--disallowedTools".into());
                args.push("Task,Skill".into());
            } else {
                args.push("--permission-mode".into());
                args.push("acceptEdits".into());
                args.push("--allowedTools".into());
                args.push(CLAUDE_TIERED_ALLOWED_TOOLS.into());
                args.push("--disallowedTools".into());
                args.push("Task,Skill".into());
            }
            args.push("--".into());
            args.push(spec.prompt.clone());
            "claude".to_string()
        }
        EngineKind::Codex => {
            // All codex exec flags MUST precede the `resume` subcommand token.
            let is_resume = spec
                .resume_session_id
                .as_deref()
                .is_some_and(|s| !s.is_empty());
            args.extend(
                ["exec", "--json", "--skip-git-repo-check"]
                    .into_iter()
                    .map(String::from),
            );
            if !is_resume {
                args.push("--no-subagents".into());
                args.push("--no-read-memories".into());
            }
            args.push("--ignore-rules".into());
            args.push("-C".into());
            args.push(spec.worktree_path.to_string_lossy().into_owned());
            for dir in &spec.extra_read_dirs {
                args.push("--add-dir".into());
                args.push(dir.to_string_lossy().into_owned());
            }
            args.push("-s".into());
            args.push(if spec.read_only {
                "read-only".into()
            } else {
                "workspace-write".into()
            });
            if !spec.read_only && spec.safety_mode == SafetyMode::Yolo {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            }
            args.push("-c".into());
            args.push("approval_policy=\"never\"".into());
            args.push("-c".into());
            args.push("project_doc_max_bytes=0".into());
            let hot = spec.hot_context_body.trim();
            if !hot.is_empty() {
                args.push("-c".into());
                args.push(format!("developer_instructions={}", toml_quote(hot)));
            }
            let exe = spec.swarmoo_exe.to_string_lossy();
            let home = spec.paths.home().to_string_lossy();
            args.push("-c".into());
            args.push(format!("mcp_servers.swarmoo.command={}", toml_quote(&exe)));
            args.push("-c".into());
            args.push("mcp_servers.swarmoo.args=[\"mcp\"]".into());
            let mut mcp_env_pairs = vec![
                format!("SWARMOO_HOME={}", toml_quote(&home)),
                format!("SWARMOO_BOT_ID={}", toml_quote(&spec.run_id)),
                format!("SWARMOO_RUN_ID={}", toml_quote(&spec.run_id)),
                format!("SWARMOO_PROJECT_ID={}", toml_quote(&spec.project_id)),
                format!("SWARMOO_TASK_ID={}", toml_quote(&spec.task_id)),
                format!("SWARMOO_BUNDLE_HASH={}", toml_quote(&spec.bundle_hash)),
            ];
            if let Some(id) = orch_id {
                mcp_env_pairs.push(format!("SWARMOO_ORCHESTRATION_ID={}", toml_quote(id)));
            }
            if let Some(id) = milestone_id {
                mcp_env_pairs.push(format!("SWARMOO_MILESTONE_ID={}", toml_quote(id)));
            }
            if let Some(generation) = spec.generation {
                mcp_env_pairs.push(format!(
                    "SWARMOO_GENERATION={}",
                    toml_quote(&generation.to_string())
                ));
            }
            if let Some(id) = handoff_id {
                mcp_env_pairs.push(format!("SWARMOO_HANDOFF_ID={}", toml_quote(id)));
            }
            args.push("-c".into());
            args.push(format!(
                "mcp_servers.swarmoo.env={{{}}}",
                mcp_env_pairs.join(",")
            ));
            if worker_token.is_some() {
                args.push("-c".into());
                args.push("mcp_servers.swarmoo.env_vars=[\"SWARMOO_WORKER_TOKEN\"]".into());
            }
            args.push("-c".into());
            args.push("mcp_servers.swarmoo.default_tools_approval_mode=\"approve\"".into());
            if let Some(m) = model {
                args.push("-m".into());
                args.push(m.to_string());
            }
            if let Some(e) = effort {
                args.push("--effort".into());
                args.push(e.to_string());
            }
            if let Some(sid) = spec.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
                args.push("resume".into());
                args.push(sid.to_string());
            }
            args.push(spec.prompt.clone());
            "codex".to_string()
        }
        EngineKind::Agy => {
            let settings_path = write_agy_settings(
                &profile_dir,
                &spec.worktree_path,
                &spec.extra_read_dirs,
                &spec.swarmoo_exe,
                spec.read_only,
            )?;
            args.extend(
                ["--output-format", "stream-json", "--disable-slash-commands"]
                    .into_iter()
                    .map(String::from),
            );
            args.push("--settings".into());
            args.push(settings_path.to_string_lossy().into_owned());
            args.push("--add-dir".into());
            args.push(profile_dir.to_string_lossy().into_owned());
            for dir in &spec.extra_read_dirs {
                args.push("--add-dir".into());
                args.push(dir.to_string_lossy().into_owned());
            }
            if let Some(sid) = spec.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
                args.push("--conversation".into());
                args.push(sid.to_string());
            }
            if spec.read_only {
                // Intentionally omit --sandbox so AGY can reach ~/.swarmoo/daemon.sock.
                args.push("--mode".into());
                args.push("plan".into());
            } else if spec.safety_mode == SafetyMode::Yolo {
                args.push("--dangerously-skip-permissions".into());
                args.push("--mode".into());
                args.push("auto".into());
            } else {
                args.push("--mode".into());
                args.push("auto".into());
            }
            if let Some(m) = model {
                args.push("--model".into());
                args.push(m.to_string());
            }
            if let Some(e) = effort {
                args.push("--effort".into());
                args.push(e.to_string());
            }
            let hot = spec.hot_context_body.trim();
            let agy_prompt = if spec
                .resume_session_id
                .as_deref()
                .is_none_or(str::is_empty)
                && !hot.is_empty()
            {
                let cli_hint = if spec.read_only {
                    let run_ref = orch_id.unwrap_or("<run_id>");
                    format!(
                        "Headless read-only AGY rules (no MCP): inspect both worktrees using native file tools (read_file/view_file, list_dir, grep_search, find_by_name); never call read_file on .git files. NEVER run sh/bash/tests or unapproved shell commands (Daemon Ratchets already verified tests; ANY unallowed shell command aborts your turn immediately). Invoke shell commands ONLY as standalone single commands (never `;`, `&&`, or `git -C`): swarmoo bb get --namespace project:{} --key <k>, swarmoo bb list, swarmoo skill list, swarmoo skill read <id>, swarmoo task review --task {} --summary \"<text>\" [--winner a|b] [--approve | --reject --blocker \"<file>:<line>:<rationale>\"] [--nit \"<rationale>\"], swarmoo orchestrate list, swarmoo orchestrate show {run_ref}, swarmoo orchestrate handoff {run_ref}, swarmoo orchestrate propose-plan {run_ref} --json <payload>, swarmoo orchestrate audit {run_ref} <milestone_scope> --layer <spec_conformance|adversarial_audit|challenge> --approved <true|false> --summary \"<text>\", swarmoo orchestrate bus post|read|ack {run_ref} ...",
                        spec.project_id, spec.task_id
                    )
                } else {
                    format!(
                        "Use swarmoo CLI (no MCP): swarmoo project list, swarmoo bb get/set, swarmoo skill list, swarmoo skill read <id>, swarmoo task pow --task {} --command \"<cmd>\" --exit-code 0 --summary \"<text>\" --diff-stat \"<stat>\"",
                        spec.task_id
                    )
                };
                format!("{hot}\n\n{cli_hint}\n\n{}", spec.prompt)
            } else {
                spec.prompt.clone()
            };
            args.push("-p".into());
            args.push(agy_prompt);
            "agy".to_string()
        }
        _ => return Err(AdapterError::UnsupportedHeadlessEngine(spec.engine)),
    };

    Ok(WorkerLaunchPlan {
        program,
        args,
        env,
        cwd: spec.worktree_path.clone(),
        profile_dir,
        mcp_config_path,
    })
}

/// Pure NDJSON stream normalizer for `claude -p --output-format stream-json`,
/// `codex exec --json`, and `agy -p --output-format stream-json`.
pub fn parse_stream_json_line(engine: EngineKind, line: &str) -> Vec<WorkerStreamEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return vec![WorkerStreamEvent::RawLine {
            line: trimmed.to_string(),
        }];
    };

    match engine {
        EngineKind::ClaudeCode => parse_claude_event(&val, trimmed),
        EngineKind::Codex => parse_codex_event(&val, trimmed),
        EngineKind::Agy => parse_agy_event(&val, trimmed),
        _ => vec![WorkerStreamEvent::RawLine {
            line: trimmed.to_string(),
        }],
    }
}

fn parse_claude_event(val: &Value, raw: &str) -> Vec<WorkerStreamEvent> {
    let mut out = Vec::new();
    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "system" => {
            if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            }
        }
        "assistant" => {
            if let Some(blocks) = val
                .pointer("/message/content")
                .and_then(Value::as_array)
            {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(text) = b.get("text").and_then(Value::as_str) {
                                out.push(WorkerStreamEvent::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                        "tool_use" => {
                            let tool = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                            let summary = summarize_value(b.get("input"));
                            out.push(WorkerStreamEvent::ToolCall {
                                tool: tool.to_string(),
                                summary,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        "user" => {
            if let Some(blocks) = val
                .pointer("/message/content")
                .and_then(Value::as_array)
            {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let tool = b
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        let is_error = b
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let summary = summarize_value(b.get("content"));
                        out.push(WorkerStreamEvent::ToolResult {
                            tool: tool.to_string(),
                            is_error,
                            summary,
                        });
                    }
                }
            }
        }
        "result" => {
            if let Some(sid) = val.get("session_id").and_then(Value::as_str) {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            }
            push_usage(&mut out, val.get("usage"));
            let is_error = val
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let summary = val
                .get("result")
                .and_then(Value::as_str)
                .or_else(|| val.get("subtype").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            if is_error && looks_rate_limited(&summary) {
                out.push(WorkerStreamEvent::RateLimited {
                    resets_at_epoch_secs: None,
                    detail: truncate(&summary, 240),
                });
            }
            out.push(WorkerStreamEvent::TurnCompleted {
                is_error,
                summary: truncate(&summary, 240),
            });
        }
        _ => out.push(WorkerStreamEvent::RawLine {
            line: raw.to_string(),
        }),
    }
    out
}

fn parse_codex_event(val: &Value, raw: &str) -> Vec<WorkerStreamEvent> {
    let mut out = Vec::new();
    match val.get("type").and_then(Value::as_str).unwrap_or("") {
        "thread.started" => {
            if let Some(sid) = val
                .get("thread_id")
                .or_else(|| val.get("session_id"))
                .and_then(Value::as_str)
            {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            }
        }
        "item.started" => {
            if let Some(item) = val.get("item") {
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "command_execution" => {
                        let cmd = item
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        out.push(WorkerStreamEvent::ToolCall {
                            tool: "shell".into(),
                            summary: truncate(cmd, 160),
                        });
                    }
                    "mcp_tool_call" => {
                        let tool = item
                            .get("tool")
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("mcp");
                        out.push(WorkerStreamEvent::ToolCall {
                            tool: tool.to_string(),
                            summary: summarize_value(item.get("arguments")),
                        });
                    }
                    _ => {}
                }
            }
        }
        "item.completed" => {
            if let Some(item) = val.get("item") {
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "agent_message" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            out.push(WorkerStreamEvent::TextDelta {
                                text: text.to_string(),
                            });
                        }
                    }
                    "command_execution" => {
                        let exit = item.get("exit_code").and_then(Value::as_i64).unwrap_or(0);
                        let summary = item
                            .get("aggregated_output")
                            .and_then(Value::as_str)
                            .or_else(|| item.get("command").and_then(Value::as_str))
                            .unwrap_or("");
                        out.push(WorkerStreamEvent::ToolResult {
                            tool: "shell".into(),
                            is_error: exit != 0,
                            summary: truncate(summary, 160),
                        });
                    }
                    "mcp_tool_call" => {
                        let tool = item
                            .get("tool")
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("mcp");
                        let is_error = item.get("error").is_some_and(|e| !e.is_null())
                            || item.get("status").and_then(Value::as_str) == Some("failed");
                        let summary = summarize_value(
                            item.get("error").or_else(|| item.get("result")),
                        );
                        out.push(WorkerStreamEvent::ToolResult {
                            tool: tool.to_string(),
                            is_error,
                            summary,
                        });
                    }
                    _ => {}
                }
            }
        }
        "turn.completed" => {
            push_usage(&mut out, val.get("usage"));
            out.push(WorkerStreamEvent::TurnCompleted {
                is_error: false,
                summary: String::new(),
            });
        }
        "turn.failed" | "error" => {
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("codex error")
                .to_string();
            if looks_rate_limited(&msg) {
                out.push(WorkerStreamEvent::RateLimited {
                    resets_at_epoch_secs: None,
                    detail: truncate(&msg, 240),
                });
            }
            out.push(WorkerStreamEvent::TurnCompleted {
                is_error: true,
                summary: truncate(&msg, 240),
            });
        }
        _ => out.push(WorkerStreamEvent::RawLine {
            line: raw.to_string(),
        }),
    }
    out
}

fn parse_agy_event(val: &Value, raw: &str) -> Vec<WorkerStreamEvent> {
    let mut out = Vec::new();
    let ev_type = val
        .get("event")
        .or_else(|| val.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let session_id = val
        .get("conversation_id")
        .or_else(|| val.get("session_id"))
        .or_else(|| val.pointer("/step_update/conversation_id"))
        .or_else(|| val.pointer("/result/conversation_id"))
        .or_else(|| val.pointer("/result/session_id"))
        .and_then(Value::as_str);

    match ev_type {
        "system" | "init" => {
            if let Some(sid) = session_id {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            }
        }
        "step_update" => {
            if let Some(su) = val.get("step_update") {
                if let Some(sid) = session_id {
                    out.push(WorkerStreamEvent::SessionStarted {
                        cli_session_id: sid.to_string(),
                    });
                }
                let step_type = su.get("step_type").and_then(Value::as_str).unwrap_or("");
                if let Some(delta) = su
                    .get("text_delta")
                    .or_else(|| su.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    out.push(WorkerStreamEvent::TextDelta {
                        text: delta.to_string(),
                    });
                } else if step_type == "tool_call" || step_type == "tool_use" {
                    let tool = su
                        .get("tool_name")
                        .or_else(|| su.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    out.push(WorkerStreamEvent::ToolCall {
                        tool: tool.to_string(),
                        summary: summarize_value(su.get("args").or_else(|| su.get("input"))),
                    });
                } else if step_type == "tool_result" {
                    let tool = su
                        .get("tool_name")
                        .or_else(|| su.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let is_error = su
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    out.push(WorkerStreamEvent::ToolResult {
                        tool: tool.to_string(),
                        is_error,
                        summary: summarize_value(su.get("output").or_else(|| su.get("content"))),
                    });
                }
                push_usage(&mut out, su.get("usage"));
            }
        }
        "assistant" => {
            if let Some(text) = val.get("text").and_then(Value::as_str) {
                out.push(WorkerStreamEvent::TextDelta {
                    text: text.to_string(),
                });
            } else if let Some(blocks) = val
                .pointer("/message/content")
                .and_then(Value::as_array)
            {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(text) = b.get("text").and_then(Value::as_str) {
                                out.push(WorkerStreamEvent::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                        "tool_use" | "tool_call" => {
                            let tool = b.get("name").and_then(Value::as_str).unwrap_or("tool");
                            out.push(WorkerStreamEvent::ToolCall {
                                tool: tool.to_string(),
                                summary: summarize_value(b.get("input").or_else(|| b.get("args"))),
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
        "tool_use" | "tool_call" => {
            let tool = val.get("name").and_then(Value::as_str).unwrap_or("tool");
            out.push(WorkerStreamEvent::ToolCall {
                tool: tool.to_string(),
                summary: summarize_value(val.get("input").or_else(|| val.get("args"))),
            });
        }
        "tool_result" => {
            let tool = val
                .get("name")
                .or_else(|| val.get("tool_use_id"))
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let is_error = val
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.push(WorkerStreamEvent::ToolResult {
                tool: tool.to_string(),
                is_error,
                summary: summarize_value(val.get("content").or_else(|| val.get("output"))),
            });
        }
        "result" => {
            let res = val
                .get("result")
                .filter(|v| v.is_object())
                .unwrap_or(val);
            if let Some(sid) = session_id {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            }
            push_usage(&mut out, res.get("usage").or_else(|| val.get("usage")));
            let is_error = res
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    res.get("status")
                        .and_then(Value::as_str)
                        .is_some_and(|s| {
                            !s.eq_ignore_ascii_case("SUCCESS") && !s.eq_ignore_ascii_case("OK")
                        })
                });
            let summary = res
                .get("response")
                .or_else(|| res.get("result"))
                .or_else(|| res.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if is_error && looks_rate_limited(&summary) {
                out.push(WorkerStreamEvent::RateLimited {
                    resets_at_epoch_secs: None,
                    detail: truncate(&summary, 240),
                });
            }
            out.push(WorkerStreamEvent::TurnCompleted {
                is_error,
                summary: truncate(&summary, 240),
            });
        }
        _ => {
            if let Some(sid) = session_id {
                out.push(WorkerStreamEvent::SessionStarted {
                    cli_session_id: sid.to_string(),
                });
            } else {
                out.push(WorkerStreamEvent::RawLine {
                    line: raw.to_string(),
                });
            }
        }
    }
    out
}

fn push_usage(out: &mut Vec<WorkerStreamEvent>, usage: Option<&Value>) {
    let Some(u) = usage else {
        return;
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    if input_tokens > 0 || output_tokens > 0 {
        out.push(WorkerStreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
        });
    }
}

fn summarize_value(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    match v {
        Value::String(s) => truncate(s, 160),
        other => truncate(&other.to_string(), 160),
    }
}

fn looks_rate_limited(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["rate limit", "quota exceeded", "too many requests", "429", "usage limit"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
