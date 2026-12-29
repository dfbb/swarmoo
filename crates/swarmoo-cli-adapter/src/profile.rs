use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::json;
use swarmoo_core::{BotRole, EngineKind, SafetyMode, SwarmooPaths};

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("engine {0:?} does not support headless worker execution")]
    UnsupportedHeadlessEngine(EngineKind),
}

#[derive(Debug, Clone)]
pub struct ProfileSpec {
    pub paths: SwarmooPaths,
    pub bot_id: String,
    pub project_id: String,
    pub engine: EngineKind,
    pub role: BotRole,
    pub safety_mode: SafetyMode,
    pub bare_profile: bool,
    pub read_only: bool,
    pub mcp_enabled: bool,
    pub swarmoo_exe: PathBuf,
    pub real_path: OsString,
    pub shim_dir: Option<PathBuf>,
    pub account_source_dir: Option<PathBuf>,
    pub worktree_path: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub hot_context: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CliCapabilities {
    pub effective_mcp: bool,
    pub native_hot_memory: bool,
    pub supports_headless: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub profile_dir: Option<PathBuf>,
    pub mcp_config_path: Option<PathBuf>,
    pub capabilities: CliCapabilities,
}

pub fn is_bare_profile_default(role: BotRole) -> bool {
    role.default_bare_profile()
}

pub(crate) fn is_concrete_model(model: Option<&str>) -> Option<&str> {
    let raw = model?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "default"
            | "auto"
            | "default-planner"
            | "default-coder"
            | "default-reviewer"
            | "cheap-summarizer"
    ) {
        return None;
    }
    Some(raw)
}

pub(crate) fn is_concrete_effort(effort: Option<&str>) -> Option<&str> {
    let raw = effort?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "default" | "auto") {
        return None;
    }
    Some(raw)
}

pub fn build_launch_plan(spec: &ProfileSpec) -> Result<LaunchPlan, AdapterError> {
    let real_path_str = spec.real_path.to_string_lossy().into_owned();
    let mut path_entries: Vec<PathBuf> = Vec::new();
    if let Some(dir) = &spec.shim_dir {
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

    let hot_context_path = spec.paths.profile_dir(&spec.bot_id).join("hot_context.md");
    // Always export Swarmoo socket & identity env vars even when Tier-2 overrides HOME.
    let mut env = vec![
        (
            "SWARMOO_HOME".to_string(),
            spec.paths.home().to_string_lossy().into_owned(),
        ),
        ("SWARMOO_BOT_ID".to_string(), spec.bot_id.clone()),
        ("SWARMOO_PROJECT_ID".to_string(), spec.project_id.clone()),
        ("SWARMOO_REAL_PATH".to_string(), real_path_str),
        (
            "SWARMOO_HOT_CONTEXT".to_string(),
            hot_context_path.to_string_lossy().into_owned(),
        ),
        ("PATH".to_string(), child_path),
    ];

    let needs_engine_settings = matches!(spec.engine, EngineKind::Agy | EngineKind::ClaudeCode);
    let profile_dir = if spec.bare_profile
        || spec.account_source_dir.is_some()
        || spec.mcp_enabled
        || needs_engine_settings
    {
        let dir = spec.paths.profile_dir(&spec.bot_id);
        fs::create_dir_all(&dir)?;
        Some(dir)
    } else {
        None
    };

    let model = is_concrete_model(spec.model.as_deref());
    let effort = is_concrete_effort(spec.effort.as_deref());
    let hot_context = spec
        .hot_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut args = Vec::new();
    let mut mcp_config_path = None;
    let mut capabilities = CliCapabilities::default();
    let program = match spec.engine {
        EngineKind::ClaudeCode => {
            if let Some(pdir) = &profile_dir {
                if spec.account_source_dir.is_some() {
                    env.push((
                        "CLAUDE_CONFIG_DIR".into(),
                        pdir.to_string_lossy().into_owned(),
                    ));
                    link_whitelisted_auth(
                        spec.account_source_dir.as_deref(),
                        pdir,
                        &[".credentials.json", "credentials.json"],
                    )?;
                }
                // Suppress user-plugin hooks (e.g. superpowers:*) without --safe-mode
                // (which disables --mcp-config) or --setting-sources local (which drops OAuth).
                let settings_path = write_claude_settings(pdir)?;
                args.push("--settings".into());
                args.push(settings_path.to_string_lossy().into_owned());
                if spec.bare_profile {
                    let mcp_path = write_mcp_config(pdir, spec.mcp_enabled, &spec.swarmoo_exe)?;
                    args.push("--strict-mcp-config".into());
                    args.push("--mcp-config".into());
                    args.push(mcp_path.to_string_lossy().into_owned());
                    args.push("--no-chrome".into());
                    env.push(("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into()));
                    env.push(("CLAUDE_CODE_DISABLE_FILE_MENTIONS".into(), "1".into()));
                    mcp_config_path = Some(mcp_path);
                } else if spec.mcp_enabled {
                    let mcp_path = write_mcp_config(pdir, true, &spec.swarmoo_exe)?;
                    args.push("--strict-mcp-config".into());
                    args.push("--mcp-config".into());
                    args.push(mcp_path.to_string_lossy().into_owned());
                    mcp_config_path = Some(mcp_path);
                }
            }
            args.push("--disable-slash-commands".into());
            if spec.read_only {
                // Enforce read-only strictly via tool registry (never `--permission-mode plan`,
                // which triggers Plan Mode file-writes and blocks MCP task_review/inbox_send).
                args.push("--allowedTools".into());
                args.push(if spec.mcp_enabled {
                    "Read,Glob,Grep,mcp__swarmoo__skill_list,mcp__swarmoo__skill_read,mcp__swarmoo__project_list,mcp__swarmoo__bb_get,mcp__swarmoo__bb_search,mcp__swarmoo__inbox_send,mcp__swarmoo__inbox_list,mcp__swarmoo__inbox_ack,mcp__swarmoo__chat_post,mcp__swarmoo__chat_list,mcp__swarmoo__bot_list,mcp__swarmoo__task_list,mcp__swarmoo__task_review".into()
                } else {
                    "Read,Glob,Grep".into()
                });
                args.push("--disallowedTools".into());
                args.push("Edit,Write,NotebookEdit,Bash,Task,Skill,mcp__swarmoo__bb_cas_set,mcp__swarmoo__bot_spawn,mcp__swarmoo__task_create,mcp__swarmoo__task_submit_pow".into());
            } else {
                if spec.safety_mode == SafetyMode::Yolo {
                    args.push("--dangerously-skip-permissions".into());
                }
                args.push("--allowedTools".into());
                args.push(if spec.mcp_enabled {
                    "mcp__swarmoo__*,Bash(swarmoo *)".into()
                } else {
                    "Bash(swarmoo *)".into()
                });
                args.push("--disallowedTools".into());
                args.push("Task,Skill".into());
            }
            if let Some(ctx) = hot_context {
                args.push("--append-system-prompt".into());
                args.push(ctx.to_string());
            }
            if let Some(model) = model {
                args.push("--model".into());
                args.push(model.to_string());
            }
            if let Some(effort) = effort {
                args.push("--effort".into());
                args.push(effort.to_string());
            }
            capabilities = CliCapabilities {
                effective_mcp: spec.mcp_enabled && mcp_config_path.is_some(),
                native_hot_memory: true,
                supports_headless: true,
            };
            "claude".to_string()
        }
        EngineKind::Codex => {
            // Run isolated from Codex's shared background app-server daemon so
            // per-bot SWARMOO_* env vars, PATH shims, and swarmoo CLI remain intact.
            args.push("--no-daemon".into());
            if let Some(pdir) = &profile_dir {
                if spec.account_source_dir.is_some() {
                    env.push(("CODEX_HOME".into(), pdir.to_string_lossy().into_owned()));
                    link_whitelisted_auth(
                        spec.account_source_dir.as_deref(),
                        pdir,
                        &["auth.json", "config.toml"],
                    )?;
                }
                if spec.bare_profile {
                    if !pdir.join("config.toml").exists() {
                        fs::write(
                            pdir.join("config.toml"),
                            "[features]\nmulti_agent = false\nplugins = false\nmemories = false\n",
                        )?;
                    }
                    args.extend(
                        [
                            "-c",
                            "project_doc_max_bytes=0",
                            "--disable",
                            "multi_agent",
                            "--disable",
                            "plugins",
                            "--disable",
                            "memories",
                        ]
                        .into_iter()
                        .map(String::from),
                    );
                }
            }
            if spec.mcp_enabled {
                let exe = spec.swarmoo_exe.to_string_lossy();
                let home = spec.paths.home().to_string_lossy();
                args.push("-c".into());
                args.push(format!("mcp_servers.swarmoo.command={}", toml_quote(&exe)));
                args.push("-c".into());
                args.push("mcp_servers.swarmoo.args=[\"mcp\"]".into());
                args.push("-c".into());
                args.push(format!(
                    "mcp_servers.swarmoo.env={{SWARMOO_HOME={},SWARMOO_BOT_ID={},SWARMOO_PROJECT_ID={}}}",
                    toml_quote(&home),
                    toml_quote(&spec.bot_id),
                    toml_quote(&spec.project_id),
                ));
                args.push("-c".into());
                args.push("mcp_servers.swarmoo.default_tools_approval_mode=\"approve\"".into());
            }
            if let Some(ctx) = hot_context {
                args.push("-c".into());
                args.push(format!("developer_instructions={}", toml_quote(ctx)));
            }
            if spec.read_only {
                args.push("-s".into());
                args.push("read-only".into());
            } else if spec.safety_mode == SafetyMode::Yolo {
                args.push("--dangerously-bypass-approvals-and-sandbox".into());
            } else {
                args.push("-s".into());
                args.push("workspace-write".into());
            }
            if let Some(model) = model {
                args.push("-m".into());
                args.push(model.to_string());
            }
            if let Some(effort) = effort {
                args.push("-c".into());
                args.push(format!("model_reasoning_effort={}", toml_quote(effort)));
            }
            capabilities = CliCapabilities {
                effective_mcp: spec.mcp_enabled,
                native_hot_memory: true,
                supports_headless: true,
            };
            "codex".to_string()
        }
        EngineKind::Agy => {
            if let Some(pdir) = &profile_dir
                && spec.account_source_dir.is_some()
            {
                let xdg = pdir.join(".config");
                fs::create_dir_all(&xdg)?;
                env.push(("XDG_CONFIG_HOME".into(), xdg.to_string_lossy().into_owned()));
                env.push(("AGY_HOME".into(), pdir.to_string_lossy().into_owned()));
                link_whitelisted_auth(
                    spec.account_source_dir.as_deref(),
                    pdir,
                    &["auth.json", "credentials.json"],
                )?;
            }
            if spec.read_only {
                args.push("--mode".into());
                args.push("plan".into());
                args.push("--sandbox".into());
            } else if spec.safety_mode == SafetyMode::Yolo {
                args.push("--dangerously-skip-permissions".into());
                args.push("--mode".into());
                args.push("auto".into());
            } else {
                args.push("--mode".into());
                args.push("accept-edits".into());
            }
            if let Some(pdir) = &profile_dir {
                // Trust and add profile_dir in all modes so reading hot_context.md never prompts.
                let settings_path = write_agy_settings(
                    pdir,
                    &spec.worktree_path,
                    &[],
                    &spec.swarmoo_exe,
                    spec.read_only,
                )?;
                args.push("--settings".into());
                args.push(settings_path.to_string_lossy().into_owned());
                args.push("--add-dir".into());
                args.push(pdir.to_string_lossy().into_owned());
            }
            if spec.bare_profile {
                args.push("--disable-slash-commands".into());
            }
            if let Some(model) = model {
                args.push("--model".into());
                args.push(model.to_string());
            }
            if let Some(effort) = effort {
                args.push("--effort".into());
                args.push(effort.to_string());
            }
            capabilities = CliCapabilities {
                effective_mcp: false,
                native_hot_memory: false,
                supports_headless: true,
            };
            "agy".to_string()
        }
        EngineKind::OpenCode | EngineKind::Pi | EngineKind::DshTui => {
            if let Some(pdir) = &profile_dir
                && spec.bare_profile
            {
                let xdg = pdir.join(".config");
                fs::create_dir_all(&xdg)?;
                env.push(("HOME".into(), pdir.to_string_lossy().into_owned()));
                env.push(("XDG_CONFIG_HOME".into(), xdg.to_string_lossy().into_owned()));
                link_whitelisted_auth(
                    spec.account_source_dir.as_deref(),
                    pdir,
                    &["auth.json", "credentials.json", ".credentials.json"],
                )?;
            }
            if spec.engine == EngineKind::OpenCode && spec.read_only {
                let cfg = json!({
                    "permission": {
                        "read": "allow",
                        "edit": "deny",
                        "bash": "deny",
                        "task": "deny"
                    }
                });
                env.push(("OPENCODE_CONFIG_CONTENT".into(), cfg.to_string()));
            }
            if let Some(model) = model {
                args.push("--model".into());
                args.push(model.to_string());
            }
            match spec.engine {
                EngineKind::OpenCode => "opencode".to_string(),
                EngineKind::Pi => "pi".to_string(),
                EngineKind::DshTui => "dsh-tui".to_string(),
                _ => unreachable!(),
            }
        }
    };

    Ok(LaunchPlan {
        program,
        args,
        env,
        cwd: spec.worktree_path.clone(),
        profile_dir,
        mcp_config_path,
        capabilities,
    })
}

pub(crate) fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn write_claude_settings(profile_dir: &Path) -> Result<PathBuf, AdapterError> {
    let path = profile_dir.join("claude_settings.json");
    let body = json!({ "disableAllHooks": true });
    fs::write(&path, serde_json::to_string_pretty(&body)?)?;
    Ok(path)
}

pub(crate) fn write_agy_settings(
    profile_dir: &Path,
    worktree_path: &Path,
    extra_read_dirs: &[PathBuf],
    swarmoo_exe: &Path,
    read_only: bool,
) -> Result<PathBuf, AdapterError> {
    let path = profile_dir.join("agy_settings.json");
    let mut trusted = Vec::new();
    for dir in [worktree_path, profile_dir]
        .into_iter()
        .chain(extra_read_dirs.iter().map(PathBuf::as_path))
    {
        let raw = dir.to_string_lossy().into_owned();
        if !trusted.contains(&raw) {
            trusted.push(raw);
        }
        if let Ok(canon) = fs::canonicalize(dir) {
            let canon_str = canon.to_string_lossy().into_owned();
            if !trusted.contains(&canon_str) {
                trusted.push(canon_str);
            }
        }
    }
    let allow: Vec<String> = if read_only {
        const RO_SUBCOMMANDS: &[&str] = &[
            "--help",
            "project list",
            "bot list",
            "task --help",
            "task list",
            "task review",
            "bb --help",
            "bb get",
            "bb list",
            "bb search",
            "inbox list",
            "inbox send",
            "orchestrate list",
            "orchestrate show",
            "orchestrate handoff",
            "orchestrate propose-plan",
            "orchestrate audit",
            "orchestrate bus post",
            "orchestrate bus read",
            "orchestrate bus ack",
            "chat list",
            "chat post",
            "msg",
            "skill --help",
            "skill list",
            "skill read",
            "status",
        ];
        const RO_INSPECT_COMMANDS: &[&str] = &[
            "git status",
            "git diff",
            "git log",
            "git show",
            "git ls-files",
            "ls",
            "cat",
            "head",
            "tail",
            "wc",
            "grep",
            "rg",
        ];
        let exe = swarmoo_exe.to_string_lossy();
        let mut entries: Vec<String> = RO_SUBCOMMANDS
            .iter()
            .map(|sub| format!("command(swarmoo {sub})"))
            .collect();
        if !exe.is_empty() && exe != "swarmoo" {
            entries.extend(
                RO_SUBCOMMANDS
                    .iter()
                    .map(|sub| format!("command({exe} {sub})")),
            );
        }
        entries.extend(
            RO_INSPECT_COMMANDS
                .iter()
                .map(|cmd| format!("command({cmd})")),
        );
        entries
    } else {
        vec![
            "command(swarmoo)".into(),
            format!("command({})", swarmoo_exe.display()),
        ]
    };
    let body = json!({
        "trustedWorkspaces": trusted,
        "permissions": { "allow": allow },
    });
    fs::write(&path, serde_json::to_string_pretty(&body)?)?;
    Ok(path)
}

pub(crate) fn write_mcp_config(
    profile_dir: &Path,
    enabled: bool,
    swarmoo_exe: &Path,
) -> Result<PathBuf, AdapterError> {
    let path = profile_dir.join("mcp.json");
    let body = if enabled {
        json!({
            "mcpServers": {
                "swarmoo": {
                    "command": swarmoo_exe.to_string_lossy(),
                    "args": ["mcp"]
                }
            }
        })
    } else {
        json!({ "mcpServers": {} })
    };
    fs::write(&path, serde_json::to_string_pretty(&body)?)?;
    Ok(path)
}

/// Links or copies whitelisted auth files by filename without ever reading or parsing contents.
fn link_whitelisted_auth(
    source_dir: Option<&Path>,
    profile_dir: &Path,
    filenames: &[&str],
) -> io::Result<()> {
    let Some(src_dir) = source_dir else {
        return Ok(());
    };
    for name in filenames {
        let src = src_dir.join(name);
        if !src.is_file() {
            continue;
        }
        let dst = profile_dir.join(name);
        if dst.exists() || dst.symlink_metadata().is_ok() {
            let _ = fs::remove_file(&dst);
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&src, &dst)?;
        }
        #[cfg(windows)]
        {
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}
