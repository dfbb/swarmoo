use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, bail};
use swarmoo_core::{IpcClient, IpcRequest, IpcResponse, SwarmooPaths};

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
            let real_bin = resolve_real_bin(tool, &real_path)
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

fn resolve_real_bin(tool: &str, real_path: &OsString) -> Option<PathBuf> {
    for dir in std::env::split_paths(real_path) {
        let candidate = dir.join(tool);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        for ext in [".exe", ".cmd", ".bat"] {
            let with_ext = dir.join(format!("{tool}{ext}"));
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
    }
    None
}

fn is_executable(path: &std::path::Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}
