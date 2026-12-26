use std::path::{Component, Path, PathBuf};

use swarmoo_core::SafetyMode;

use crate::git::{SAFE_GIT_ARGS, canonical_or_original, run_git};
use crate::workspace::check_write_allowlist;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyMode {
    Tiered,
    Yolo,
    ReadOnly,
}

impl From<SafetyMode> for PolicyMode {
    fn from(mode: SafetyMode) -> Self {
        match mode {
            SafetyMode::Tiered => Self::Tiered,
            SafetyMode::Yolo => Self::Yolo,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandVerdict {
    Allow {
        extra_args: Vec<String>,
        reason: Option<String>,
    },
    ApprovalRequired {
        reason: String,
    },
    Deny {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct CommandContext<'a> {
    pub mode: PolicyMode,
    pub worktree_root: &'a Path,
    pub cwd: &'a Path,
    pub primary_branch: Option<&'a str>,
    pub write_allowlist: &'a [String],
}

const EXTERNAL_SIDE_EFFECT_TOOLS: &[&str] = &[
    "curl", "wget", "gh", "ssh", "scp", "rsync", "sftp", "ftp", "nc", "netcat", "sudo", "docker",
    "podman", "kubectl", "terraform", "pulumi", "aws", "gcloud", "az", "twine", "helm", "flyctl",
    "vercel", "netlify", "wrangler",
];

const READONLY_DENIED_TOOLS: &[&str] = &[
    "rm", "rmdir", "unlink", "mv", "cp", "chmod", "chown", "touch", "mkdir", "truncate", "tee",
    "ln", "dd", "install", "patch", "curl", "wget", "gh", "ssh", "scp", "rsync", "sftp", "ftp",
    "nc", "netcat", "sudo",
];

const READONLY_ALLOWED_GIT_SUBCMDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "ls-tree",
    "cat-file",
    "blame",
    "grep",
    "describe",
    "shortlog",
    "name-rev",
    "merge-base",
    "check-ignore",
];

pub fn evaluate_command(ctx: &CommandContext<'_>, program: &str, args: &[String]) -> CommandVerdict {
    let tool = normalize_tool_name(program);
    let safe_git_extra = || SAFE_GIT_ARGS.iter().map(|a| (*a).to_string()).collect();

    if tool == "git" {
        let parsed = parse_git_invocation(args);
        if ctx.mode == PolicyMode::Yolo {
            return CommandVerdict::Allow {
                extra_args: safe_git_extra(),
                reason: None,
            };
        }
        if parsed.overrides_safe_config {
            let reason = "overriding core.fsmonitor or core.hooksPath is blocked".to_string();
            return match ctx.mode {
                PolicyMode::ReadOnly => CommandVerdict::Deny { reason },
                PolicyMode::Tiered => CommandVerdict::ApprovalRequired { reason },
                PolicyMode::Yolo => unreachable!(),
            };
        }
        return match ctx.mode {
            PolicyMode::ReadOnly => evaluate_git_readonly(&parsed, safe_git_extra()),
            PolicyMode::Tiered => evaluate_git_tiered(ctx, &parsed, safe_git_extra()),
            PolicyMode::Yolo => unreachable!(),
        };
    }

    match ctx.mode {
        PolicyMode::Yolo => CommandVerdict::Allow {
            extra_args: Vec::new(),
            reason: None,
        },
        PolicyMode::ReadOnly => evaluate_non_git_readonly(&tool, args),
        PolicyMode::Tiered => evaluate_non_git_tiered(ctx, &tool, args),
    }
}

struct GitInvocation<'a> {
    subcmd: Option<&'a str>,
    subcmd_args: &'a [String],
    overrides_safe_config: bool,
    effective_cwd: Option<PathBuf>,
}

fn parse_git_invocation(args: &[String]) -> GitInvocation<'_> {
    let mut i = 0;
    let mut overrides_safe_config = false;
    let mut effective_cwd = None;

    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-c" {
            if let Some(kv) = args.get(i + 1) {
                if is_blocked_git_config(kv) {
                    overrides_safe_config = true;
                }
                i += 2;
                continue;
            }
            break;
        }
        if let Some(kv) = arg.strip_prefix("-c") {
            if is_blocked_git_config(kv) {
                overrides_safe_config = true;
            }
            i += 1;
            continue;
        }
        if arg == "-C" {
            if let Some(dir) = args.get(i + 1) {
                effective_cwd = Some(PathBuf::from(dir));
                i += 2;
                continue;
            }
            break;
        }
        if matches!(arg, "--git-dir" | "--work-tree" | "--namespace" | "--exec-path") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return GitInvocation {
            subcmd: Some(arg),
            subcmd_args: &args[i + 1..],
            overrides_safe_config,
            effective_cwd,
        };
    }

    GitInvocation {
        subcmd: None,
        subcmd_args: &[],
        overrides_safe_config,
        effective_cwd,
    }
}

fn is_blocked_git_config(kv: &str) -> bool {
    let mut parts = kv.splitn(2, '=');
    let key = parts.next().unwrap_or(kv).trim().to_ascii_lowercase();
    let val = parts.next().map(|v| v.trim().to_ascii_lowercase());
    match key.as_str() {
        "core.hookspath" => !matches!(val.as_deref(), Some("" | "/dev/null" | "nul")),
        "core.fsmonitor" => !matches!(val.as_deref(), Some("" | "false" | "0" | "no")),
        _ => false,
    }
}

fn evaluate_git_readonly(parsed: &GitInvocation<'_>, extra_args: Vec<String>) -> CommandVerdict {
    let Some(subcmd) = parsed.subcmd else {
        return CommandVerdict::Allow {
            extra_args,
            reason: None,
        };
    };

    if READONLY_ALLOWED_GIT_SUBCMDS.contains(&subcmd) {
        return CommandVerdict::Allow {
            extra_args,
            reason: None,
        };
    }
    if subcmd == "branch" && is_readonly_branch_query(parsed.subcmd_args) {
        return CommandVerdict::Allow {
            extra_args,
            reason: None,
        };
    }
    if subcmd == "config"
        && parsed
            .subcmd_args
            .iter()
            .any(|a| matches!(a.as_str(), "--get" | "--list" | "-l" | "--show-origin"))
    {
        return CommandVerdict::Allow {
            extra_args,
            reason: None,
        };
    }

    CommandVerdict::Deny {
        reason: format!("read-only session denies mutating git command: {subcmd}"),
    }
}

fn is_readonly_branch_query(args: &[String]) -> bool {
    if args.is_empty() {
        return true;
    }
    args.iter().all(|a| {
        matches!(
            a.as_str(),
            "--list" | "-l" | "-a" | "--all" | "-r" | "--remotes" | "-v" | "-vv" | "--show-current"
        )
    })
}

fn evaluate_git_tiered(
    ctx: &CommandContext<'_>,
    parsed: &GitInvocation<'_>,
    extra_args: Vec<String>,
) -> CommandVerdict {
    let Some(subcmd) = parsed.subcmd else {
        return CommandVerdict::Allow {
            extra_args,
            reason: None,
        };
    };

    match subcmd {
        "push" => CommandVerdict::ApprovalRequired {
            reason: "git push requires human approval in tiered mode".into(),
        },
        "reset" => {
            if parsed
                .subcmd_args
                .iter()
                .any(|a| matches!(a.as_str(), "--hard" | "--merge"))
            {
                CommandVerdict::ApprovalRequired {
                    reason: "git reset --hard/--merge requires human approval".into(),
                }
            } else {
                CommandVerdict::Allow {
                    extra_args,
                    reason: None,
                }
            }
        }
        "clean" => {
            if parsed
                .subcmd_args
                .iter()
                .any(|a| a == "--force" || (a.starts_with('-') && !a.starts_with("--") && a.contains(['f', 'd', 'x'])))
            {
                CommandVerdict::ApprovalRequired {
                    reason: "destructive git clean requires human approval".into(),
                }
            } else {
                CommandVerdict::Allow {
                    extra_args,
                    reason: None,
                }
            }
        }
        "merge" | "rebase" | "cherry-pick" => {
            let cwd = parsed.effective_cwd.as_deref().unwrap_or(ctx.cwd);
            let on_primary = current_branch(cwd)
                .map(|b| is_primary_branch(&b, ctx.primary_branch))
                .unwrap_or(false);
            let mentions_primary = parsed
                .subcmd_args
                .iter()
                .any(|a| !a.starts_with('-') && is_primary_branch(a, ctx.primary_branch));
            if on_primary || mentions_primary {
                CommandVerdict::ApprovalRequired {
                    reason: format!("git {subcmd} involving primary branch requires human approval"),
                }
            } else {
                CommandVerdict::Allow {
                    extra_args,
                    reason: None,
                }
            }
        }
        "commit" => {
            if ctx.write_allowlist.is_empty() {
                return CommandVerdict::Allow {
                    extra_args,
                    reason: None,
                };
            }
            match check_write_allowlist(ctx.worktree_root, ctx.write_allowlist, None) {
                Ok(report) if report.is_ok() => CommandVerdict::Allow {
                    extra_args,
                    reason: None,
                },
                Ok(report) => CommandVerdict::ApprovalRequired {
                    reason: format!(
                        "git commit touches paths outside write_allowlist: {}",
                        report.violations.join(", ")
                    ),
                },
                Err(err) => CommandVerdict::Deny {
                    reason: format!("failed to verify write_allowlist before git commit: {err}"),
                },
            }
        }
        _ => CommandVerdict::Allow {
            extra_args,
            reason: None,
        },
    }
}

fn evaluate_non_git_readonly(tool: &str, args: &[String]) -> CommandVerdict {
    if READONLY_DENIED_TOOLS.contains(&tool) {
        return CommandVerdict::Deny {
            reason: format!("read-only session denies mutating command: {tool}"),
        };
    }
    if matches!(tool, "sed" | "perl")
        && args.iter().any(|a| a == "-i" || a.starts_with("-i"))
    {
        return CommandVerdict::Deny {
            reason: format!("read-only session denies in-place {tool} edit"),
        };
    }
    if tool == "find" && args.iter().any(|a| matches!(a.as_str(), "-delete" | "-exec" | "-execdir"))
    {
        return CommandVerdict::Deny {
            reason: "read-only session denies mutating find flags".into(),
        };
    }
    CommandVerdict::Allow {
        extra_args: Vec::new(),
        reason: None,
    }
}

fn evaluate_non_git_tiered(ctx: &CommandContext<'_>, tool: &str, args: &[String]) -> CommandVerdict {
    if EXTERNAL_SIDE_EFFECT_TOOLS.contains(&tool) {
        return CommandVerdict::ApprovalRequired {
            reason: format!("external side-effect command '{tool}' requires human approval"),
        };
    }
    if matches!(tool, "npm" | "pnpm" | "yarn" | "cargo" | "pip")
        && args.first().is_some_and(|a| matches!(a.as_str(), "publish" | "upload"))
    {
        return CommandVerdict::ApprovalRequired {
            reason: format!("{tool} publish requires human approval"),
        };
    }
    if matches!(tool, "rm" | "rmdir" | "unlink") {
        let mut after_double_dash = false;
        let is_recursive = args.iter().take_while(|a| a.as_str() != "--").any(|a| {
            a == "--recursive"
                || (a.starts_with('-') && !a.starts_with("--") && a.contains(['r', 'R']))
        });
        for arg in args {
            if !after_double_dash && arg == "--" {
                after_double_dash = true;
                continue;
            }
            if !after_double_dash && arg.starts_with('-') {
                continue;
            }
            let in_worktree = is_path_inside_worktree(ctx.worktree_root, ctx.cwd, arg);
            let allow_temp = !is_lexically_inside(ctx.worktree_root, ctx.cwd, arg)
                && is_safe_ephemeral_temp_target(ctx.cwd, arg, is_recursive);
            if !in_worktree && !allow_temp {
                return CommandVerdict::ApprovalRequired {
                    reason: format!(
                        "{tool} target '{arg}' escapes worktree root '{}'",
                        ctx.worktree_root.display()
                    ),
                };
            }
        }
    }
    CommandVerdict::Allow {
        extra_args: Vec::new(),
        reason: None,
    }
}

fn normalize_tool_name(program: &str) -> String {
    let base = Path::new(program)
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| program.to_ascii_lowercase());
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(stripped) = base.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    base
}

fn current_branch(cwd: &Path) -> Option<String> {
    let out = run_git(Some(cwd), &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        None
    } else {
        Some(branch)
    }
}

fn is_primary_branch(branch: &str, configured: Option<&str>) -> bool {
    let normalized = branch
        .strip_prefix("refs/heads/")
        .or_else(|| branch.strip_prefix("origin/"))
        .unwrap_or(branch);
    if matches!(normalized, "main" | "master") {
        return true;
    }
    configured.is_some_and(|p| p == normalized)
}

fn is_safe_ephemeral_temp_target(cwd: &Path, raw_target: &str, is_recursive: bool) -> bool {
    if raw_target.is_empty()
        || raw_target.starts_with('~')
        || raw_target.contains(['*', '?', '['])
        || Path::new(raw_target)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let tmp = std::env::temp_dir();
    let canon_tmp = canonical_or_original(&tmp);
    let is_shared_tmp = canon_tmp == Path::new("/tmp") || canon_tmp == Path::new("/private/tmp");
    if let Some(rel) = strict_descendant_within(&tmp, cwd, raw_target)
        && (!is_recursive || !is_shared_tmp || is_ephemeral_tmp_child(&rel))
    {
        return true;
    }
    #[cfg(unix)]
    {
        for root in [Path::new("/tmp"), Path::new("/private/tmp")] {
            if let Some(rel) = strict_descendant_within(root, cwd, raw_target)
                && (!is_recursive || is_ephemeral_tmp_child(&rel))
            {
                return true;
            }
        }
    }
    false
}

fn is_ephemeral_tmp_child(rel: &Path) -> bool {
    let Some(first) = rel.components().next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    if first.starts_with("tmp.")
        || first.starts_with("tmp-")
        || first.starts_with("mktemp")
        || first.starts_with("swarmoo-")
    {
        return true;
    }
    first.rsplit_once('.').is_some_and(|(prefix, suffix)| {
        !prefix.is_empty() && suffix.len() >= 6 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn strict_descendant_within(root: &Path, cwd: &Path, raw_target: &str) -> Option<PathBuf> {
    let canon_root = canonical_or_original(root);
    let candidate = Path::new(raw_target);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    let lexical = lexical_normalize(&joined);
    if !lexical.starts_with(&canon_root) && !lexical.starts_with(lexical_normalize(root)) {
        return None;
    }
    let resolved = resolve_deepest_existing(&lexical)?;
    if resolved == canon_root || !resolved.starts_with(&canon_root) {
        return None;
    }
    resolved.strip_prefix(&canon_root).ok().map(Path::to_path_buf)
}

fn resolve_deepest_existing(lexical: &Path) -> Option<PathBuf> {
    let mut existing = lexical;
    let mut tail = Vec::new();
    while !existing.exists() && existing.symlink_metadata().is_err() {
        let name = existing.file_name()?;
        tail.push(name.to_os_string());
        existing = existing.parent()?;
    }
    let mut resolved = canonical_or_original(existing);
    for segment in tail.into_iter().rev() {
        resolved.push(segment);
    }
    Some(resolved)
}

fn is_lexically_inside(root: &Path, cwd: &Path, raw_target: &str) -> bool {
    if raw_target.starts_with('~') {
        return false;
    }
    let canon_root = canonical_or_original(root);
    let candidate = Path::new(raw_target);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    let lexical = lexical_normalize(&joined);
    lexical.starts_with(&canon_root) || lexical.starts_with(lexical_normalize(root))
}

fn is_path_inside_worktree(worktree_root: &Path, cwd: &Path, raw_target: &str) -> bool {
    if raw_target.starts_with('~') {
        return false;
    }
    let root = canonical_or_original(worktree_root);
    let candidate = Path::new(raw_target);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        cwd.join(candidate)
    };
    let lexical = lexical_normalize(&joined);
    if !lexical.starts_with(&root) {
        // Also check against uncanonicalized root in case worktree_root itself isn't canonical.
        if !lexical.starts_with(lexical_normalize(worktree_root)) {
            return false;
        }
    }
    // Resolve deepest existing ancestor to defeat symlink escapes (e.g. link-out/secret).
    resolve_deepest_existing(&lexical).is_some_and(|resolved| resolved.starts_with(&root))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
