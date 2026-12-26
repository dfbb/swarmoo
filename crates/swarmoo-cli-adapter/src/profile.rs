use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::json;
use swarmoo_core::{BotRole, EngineKind, SwarmooPaths};

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct ProfileSpec {
    pub paths: SwarmooPaths,
    pub bot_id: String,
    pub project_id: String,
    pub engine: EngineKind,
    pub role: BotRole,
    pub bare_profile: bool,
    pub read_only: bool,
    pub mcp_enabled: bool,
    pub swarmoo_exe: PathBuf,
    pub real_path: OsString,
    pub shim_dir: Option<PathBuf>,
    pub account_source_dir: Option<PathBuf>,
    pub worktree_path: PathBuf,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub profile_dir: Option<PathBuf>,
    pub mcp_config_path: Option<PathBuf>,
}

pub fn is_bare_profile_default(role: BotRole) -> bool {
    matches!(role, BotRole::Worker | BotRole::Reviewer)
}

pub fn build_launch_plan(spec: &ProfileSpec) -> Result<LaunchPlan, AdapterError> {
    let real_path_str = spec.real_path.to_string_lossy().into_owned();
    let child_path = match &spec.shim_dir {
        Some(dir) => {
            let mut entries = vec![dir.clone()];
            entries.extend(std::env::split_paths(&spec.real_path));
            std::env::join_paths(entries)
                .unwrap_or_else(|_| spec.real_path.clone())
                .to_string_lossy()
                .into_owned()
        }
        None => real_path_str.clone(),
    };

    // Always export Swarmoo socket & identity env vars even when Tier-2 overrides HOME.
    let mut env = vec![
        (
            "SWARMOO_HOME".to_string(),
            spec.paths.home().to_string_lossy().into_owned(),
        ),
        ("SWARMOO_BOT_ID".to_string(), spec.bot_id.clone()),
        ("SWARMOO_PROJECT_ID".to_string(), spec.project_id.clone()),
        ("SWARMOO_REAL_PATH".to_string(), real_path_str),
        ("PATH".to_string(), child_path),
    ];

    let profile_dir = if spec.bare_profile {
        let dir = spec.paths.profile_dir(&spec.bot_id);
        fs::create_dir_all(&dir)?;
        Some(dir)
    } else {
        None
    };

    let mut args = Vec::new();
    let mut mcp_config_path = None;
    let program = match spec.engine {
        EngineKind::ClaudeCode => {
            if let Some(pdir) = &profile_dir {
                env.push((
                    "CLAUDE_CONFIG_DIR".into(),
                    pdir.to_string_lossy().into_owned(),
                ));
                link_whitelisted_auth(
                    spec.account_source_dir.as_deref(),
                    pdir,
                    &[".credentials.json", "credentials.json"],
                )?;
                let mcp_path = write_mcp_config(pdir, spec.mcp_enabled, &spec.swarmoo_exe)?;
                args.push("--strict-mcp-config".into());
                args.push("--mcp-config".into());
                args.push(mcp_path.to_string_lossy().into_owned());
                args.push("--disable-slash-commands".into());
                args.push("--setting-sources".into());
                args.push(String::new());
                args.push("--no-chrome".into());
                env.push(("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into()));
                env.push(("CLAUDE_CODE_DISABLE_FILE_MENTIONS".into(), "1".into()));
                mcp_config_path = Some(mcp_path);
            }
            if spec.read_only {
                args.push("--permission-mode".into());
                args.push("plan".into());
                args.push("--disallowedTools".into());
                args.push("Edit,Write,NotebookEdit,Bash,Task".into());
            } else {
                args.push("--disallowedTools".into());
                args.push("Task".into());
            }
            if let Some(model) = &spec.model {
                args.push("--model".into());
                args.push(model.clone());
            }
            "claude".to_string()
        }
        EngineKind::Codex => {
            if let Some(pdir) = &profile_dir {
                env.push(("CODEX_HOME".into(), pdir.to_string_lossy().into_owned()));
                link_whitelisted_auth(spec.account_source_dir.as_deref(), pdir, &["auth.json"])?;
                fs::write(
                    pdir.join("config.toml"),
                    "[features]\nmulti_agent = false\nplugins = false\nmemories = false\n",
                )?;
                args.extend(
                    [
                        "--ignore-user-config",
                        "--ignore-rules",
                        "-c",
                        "project_doc_max_bytes=0",
                        "--disable",
                        "multi_agent",
                        "--disable",
                        "plugins",
                        "--disable",
                        "skills",
                        "--disable",
                        "memories",
                    ]
                    .into_iter()
                    .map(String::from),
                );
            }
            args.push("-s".into());
            args.push(if spec.read_only {
                "read-only".into()
            } else {
                "workspace-write".into()
            });
            if let Some(model) = &spec.model {
                args.push("-m".into());
                args.push(model.clone());
            }
            "codex".to_string()
        }
        EngineKind::Agy => {
            if let Some(pdir) = &profile_dir {
                let xdg = pdir.join(".config");
                fs::create_dir_all(&xdg)?;
                env.push(("XDG_CONFIG_HOME".into(), xdg.to_string_lossy().into_owned()));
                env.push(("AGY_HOME".into(), pdir.to_string_lossy().into_owned()));
                link_whitelisted_auth(
                    spec.account_source_dir.as_deref(),
                    pdir,
                    &["auth.json", "credentials.json"],
                )?;
                args.push("--disable-extensions".into());
                args.push("--disable-swarm".into());
                if spec.mcp_enabled {
                    let mcp_path = write_mcp_config(pdir, true, &spec.swarmoo_exe)?;
                    args.push("--mcp-config".into());
                    args.push(mcp_path.to_string_lossy().into_owned());
                    mcp_config_path = Some(mcp_path);
                }
            }
            args.push("--sandbox".into());
            args.push(if spec.read_only {
                "read-only".into()
            } else {
                "workspace-write".into()
            });
            if let Some(model) = &spec.model {
                args.push("--model".into());
                args.push(model.clone());
            }
            "agy".to_string()
        }
        EngineKind::OpenCode | EngineKind::Pi | EngineKind::DshTui => {
            if let Some(pdir) = &profile_dir {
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
            if let Some(model) = &spec.model {
                args.push("--model".into());
                args.push(model.clone());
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
    })
}

fn write_mcp_config(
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
