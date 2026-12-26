use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use swarmoo_core::{IpcClient, IpcRequest, IpcResponse, SwarmooPaths};
use swarmoo_worktree::resolve_real_program;

pub async fn run_shim(paths: &SwarmooPaths, tool: &str, args: Vec<String>) -> Result<i32> {
    let bot_id = std::env::var("SWARMOO_BOT_ID")
        .context("SWARMOO_BOT_ID is required for swarmoo __shim")?;
    let real_path = std::env::var_os("SWARMOO_REAL_PATH")
        .context("SWARMOO_REAL_PATH is required for swarmoo __shim")?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));

    // Fail closed: do NOT auto-spawn a daemon inside a guarded shim call.
    let resp = IpcClient::request(
        &paths.ipc_socket(),
        &IpcRequest::ShimCheck {
            bot_id,
            program: tool.to_string(),
            args: args.clone(),
            cwd,
        },
    )
    .await
    .context("failed to reach swarmoo daemon for shim verdict")?;

    match resp {
        IpcResponse::ShimVerdict {
            allow: true,
            extra_args,
            ..
        } => {
            let real_bin = resolve_real_program(tool, &real_path)
                .ok_or_else(|| anyhow::anyhow!("real executable `{tool}` not found in SWARMOO_REAL_PATH"))?;
            let status = Command::new(real_bin)
                .args(extra_args)
                .args(args)
                .env("PATH", &real_path)
                .status()
                .with_context(|| format!("failed to execute real `{tool}`"))?;
            Ok(status.code().unwrap_or(1))
        }
        IpcResponse::ShimVerdict {
            allow: false,
            reason,
            ..
        } => {
            eprintln!(
                "swarmoo shim blocked `{tool}`: {}",
                reason.unwrap_or_else(|| "denied by safety policy".into())
            );
            Ok(126)
        }
        IpcResponse::Error { code, message } => {
            bail!("daemon shim check failed ({code}): {message}");
        }
        other => bail!("unexpected shim response: {other:?}"),
    }
}
