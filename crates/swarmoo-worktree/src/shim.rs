use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::WorktreeError;
use crate::git::canonical_or_original;

pub const DEFAULT_SHIM_TOOLS: &[&str] = &[
    "git", "rm", "curl", "wget", "gh", "ssh", "scp", "rsync", "sudo",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimEnv {
    pub shim_dir: PathBuf,
    pub child_path: OsString,
    pub real_path: OsString,
}

pub fn format_unix_shim(swarmoo_exe: &Path, tool: &str) -> String {
    let exe = shell_single_quote(&swarmoo_exe.to_string_lossy());
    let tool_q = shell_single_quote(tool);
    format!("#!/bin/sh\nexec {exe} __shim {tool_q} \"$@\"\n")
}

pub fn format_windows_shim(swarmoo_exe: &Path, tool: &str) -> String {
    let exe = swarmoo_exe.to_string_lossy().replace('"', "");
    format!("@echo off\r\n\"{exe}\" __shim {tool} %*\r\n")
}

pub fn generate_shims(
    shim_dir: &Path,
    swarmoo_exe: &Path,
    tools: &[&str],
) -> Result<Vec<PathBuf>, WorktreeError> {
    fs::create_dir_all(shim_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(shim_dir, fs::Permissions::from_mode(0o700))?;
    }

    let mut created = Vec::with_capacity(tools.len());
    for tool in tools {
        validate_tool_name(tool)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dest = shim_dir.join(tool);
            fs::write(&dest, format_unix_shim(swarmoo_exe, tool))?;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
            created.push(dest);
        }
        #[cfg(windows)]
        {
            let dest = shim_dir.join(format!("{tool}.cmd"));
            fs::write(&dest, format_windows_shim(swarmoo_exe, tool))?;
            created.push(dest);
        }
    }
    Ok(created)
}

pub fn strip_shim_dir_from_path(raw_path: &OsStr, shim_dir: &Path) -> OsString {
    let target = canonical_or_original(shim_dir);
    let kept: Vec<PathBuf> = env::split_paths(raw_path)
        .filter(|entry| !entry.as_os_str().is_empty())
        .filter(|entry| canonical_or_original(entry) != target && entry != shim_dir)
        .collect();
    env::join_paths(kept).unwrap_or_default()
}

pub fn build_shim_env(shim_dir: &Path, current_path: &OsStr) -> ShimEnv {
    let real_path = strip_shim_dir_from_path(current_path, shim_dir);
    let mut entries = Vec::with_capacity(8);
    entries.push(shim_dir.to_path_buf());
    entries.extend(env::split_paths(&real_path));
    let child_path = env::join_paths(entries).unwrap_or_else(|_| shim_dir.as_os_str().to_os_string());
    ShimEnv {
        shim_dir: shim_dir.to_path_buf(),
        child_path,
        real_path,
    }
}

pub fn resolve_real_program(tool: &str, real_path: &OsStr) -> Option<PathBuf> {
    if tool.is_empty() || real_path.is_empty() {
        return None;
    }
    for dir in env::split_paths(real_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(unix)]
        {
            let candidate = dir.join(tool);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        #[cfg(windows)]
        {
            for ext in ["", ".exe", ".cmd", ".bat"] {
                let name = if ext.is_empty() || tool.to_ascii_lowercase().ends_with(ext) {
                    tool.to_string()
                } else {
                    format!("{tool}{ext}")
                };
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn validate_tool_name(tool: &str) -> Result<(), WorktreeError> {
    if tool.is_empty()
        || !tool
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(WorktreeError::InvalidInput(format!(
            "invalid shim tool name: '{tool}'"
        )));
    }
    Ok(())
}

fn shell_single_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}
