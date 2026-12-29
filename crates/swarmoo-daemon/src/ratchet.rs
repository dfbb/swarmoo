use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use swarmoo_core::{AssetLayer, RatchetResult, RatchetSpec, ResolvedCapabilityBundle};
use swarmoo_worktree::worktree_changed_files;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::lease::{glob_match, normalize_rel_path};
use crate::worker_runner::{ProcessGroupGuard, configure_process_group, kill_process_group};

pub const MAX_RATCHET_OUTPUT_BYTES: usize = 4 * 1024;
pub const PROTECTED_SWARMOO_RATCHET_ID: &str = "__protected_swarmoo_dir__";
pub const WRITE_ALLOWLIST_RATCHET_ID: &str = "__write_allowlist__";
pub const UNTRUSTED_SKILL_SCRIPT_RATCHET_ID: &str = "__untrusted_skill_script__";

pub type RatchetFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetExecReq {
    pub ratchet: RatchetSpec,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillScriptTrustEntry {
    pub trusted: bool,
    pub scripts_tree_sha256: String,
}

pub type SkillScriptTrustMap = BTreeMap<(String, AssetLayer), SkillScriptTrustEntry>;

pub trait RatchetRunner: Send + Sync {
    fn run_ratchet(&self, req: RatchetExecReq) -> RatchetFuture<'_, RatchetResult>;
}

pub struct NativeRatchetRunner;

impl RatchetRunner for NativeRatchetRunner {
    fn run_ratchet(&self, req: RatchetExecReq) -> RatchetFuture<'_, RatchetResult> {
        Box::pin(async move {
            let started = Instant::now();
            let command_display = format_command(&req.ratchet);
            let mut cmd = Command::new(&req.ratchet.command);
            cmd.args(&req.ratchet.args)
                .current_dir(&req.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            configure_process_group(&mut cmd);

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(err) => {
                    return RatchetResult {
                        ratchet_id: req.ratchet.id,
                        command: command_display,
                        exit_code: -1,
                        timed_out: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                        summary: format!("failed to spawn ratchet: {err}"),
                        verified_by_daemon: true,
                    };
                }
            };
            let pgid = child.id();
            let mut job_guard = ProcessGroupGuard::attach(&child);
            let mut stdout = child.stdout.take();
            let mut stderr = child.stderr.take();

            let stdout_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut out) = stdout.take() {
                    let _ = out.read_to_end(&mut buf).await;
                }
                buf
            });
            let stderr_task = tokio::spawn(async move {
                let mut buf = Vec::new();
                if let Some(mut err) = stderr.take() {
                    let _ = err.read_to_end(&mut buf).await;
                }
                buf
            });

            let wait_res = tokio::time::timeout(req.timeout, child.wait()).await;
            let (exit_code, timed_out) = match wait_res {
                Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
                Ok(Err(err)) => {
                    stdout_task.abort();
                    stderr_task.abort();
                    return RatchetResult {
                        ratchet_id: req.ratchet.id,
                        command: command_display,
                        exit_code: -1,
                        timed_out: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                        summary: format!("ratchet wait failed: {err}"),
                        verified_by_daemon: true,
                    };
                }
                Err(_) => {
                    kill_process_group(pgid, &mut job_guard, &mut child, Duration::from_millis(500))
                        .await;
                    (-1, true)
                }
            };

            let out_bytes = stdout_task.await.unwrap_or_default();
            let err_bytes = stderr_task.await.unwrap_or_default();
            let mut combined = out_bytes;
            if !err_bytes.is_empty() {
                if !combined.is_empty() && !combined.ends_with(b"\n") {
                    combined.push(b'\n');
                }
                combined.extend_from_slice(&err_bytes);
            }
            let summary = if timed_out {
                let tail = tail_utf8(&combined, MAX_RATCHET_OUTPUT_BYTES);
                if tail.is_empty() {
                    format!("ratchet timed out after {}s", req.timeout.as_secs())
                } else {
                    format!("ratchet timed out after {}s\n{tail}", req.timeout.as_secs())
                }
            } else {
                tail_utf8(&combined, MAX_RATCHET_OUTPUT_BYTES)
            };

            RatchetResult {
                ratchet_id: req.ratchet.id,
                command: command_display,
                exit_code,
                timed_out,
                duration_ms: started.elapsed().as_millis() as u64,
                summary,
                verified_by_daemon: true,
            }
        })
    }
}

#[derive(Clone, Default)]
pub struct ScriptedRatchetRunner {
    inner: Arc<Mutex<ScriptedRatchetState>>,
}

#[derive(Default)]
struct ScriptedRatchetState {
    outcomes: BTreeMap<String, RatchetResult>,
    queue: std::collections::VecDeque<RatchetResult>,
    captured: Vec<RatchetExecReq>,
}

impl ScriptedRatchetRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_result(&self, ratchet_id: impl Into<String>, result: RatchetResult) {
        self.inner.lock().outcomes.insert(ratchet_id.into(), result);
    }

    pub fn enqueue_result(&self, result: RatchetResult) {
        self.inner.lock().queue.push_back(result);
    }

    pub fn captured_requests(&self) -> Vec<RatchetExecReq> {
        self.inner.lock().captured.clone()
    }
}

impl RatchetRunner for ScriptedRatchetRunner {
    fn run_ratchet(&self, req: RatchetExecReq) -> RatchetFuture<'_, RatchetResult> {
        let mut state = self.inner.lock();
        state.captured.push(req.clone());
        let result = state
            .queue
            .pop_front()
            .or_else(|| state.outcomes.get(&req.ratchet.id).cloned())
            .unwrap_or_else(|| RatchetResult {
                ratchet_id: req.ratchet.id.clone(),
                command: format_command(&req.ratchet),
                exit_code: 0,
                timed_out: false,
                duration_ms: 1,
                summary: "ok".into(),
                verified_by_daemon: true,
            });
        Box::pin(async move { result })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    pub size: u64,
    pub mtime_ns: u128,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub root: PathBuf,
    pub files: BTreeMap<String, FileFingerprint>,
}

impl FileSnapshot {
    /// Captures a deterministic snapshot for non-Git allowlist & `.swarmoo/**` tampering checks.
    /// Excludes `.git/`, `target/`, and `node_modules/` while tracking `.swarmoo/**` in full.
    pub fn capture(root: &Path) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        walk_snapshot(root, root, &mut files)?;
        Ok(Self {
            root: root.to_path_buf(),
            files,
        })
    }

    pub fn diff_changed_files(&self, after: &FileSnapshot) -> Vec<String> {
        let mut changed = Vec::new();
        for (path, before_fp) in &self.files {
            match after.files.get(path) {
                Some(after_fp)
                    if before_fp.size == after_fp.size && before_fp.sha256 == after_fp.sha256 => {}
                _ => changed.push(path.clone()),
            }
        }
        for path in after.files.keys() {
            if !self.files.contains_key(path) {
                changed.push(path.clone());
            }
        }
        changed.sort();
        changed.dedup();
        changed
    }
}

fn walk_snapshot(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, FileFingerprint>,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| io::Error::other(e.to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        if should_skip_snapshot_rel(&rel) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let mut hasher = Sha256::new();
            hasher.update(b"symlink:");
            hasher.update(target.to_string_lossy().as_bytes());
            out.insert(
                rel,
                FileFingerprint {
                    size: target.to_string_lossy().len() as u64,
                    mtime_ns: 0,
                    sha256: format!("{:x}", hasher.finalize()),
                },
            );
        } else if meta.file_type().is_dir() {
            walk_snapshot(root, &path, out)?;
        } else if meta.file_type().is_file() {
            let bytes = fs::read(&path)?;
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.insert(
                rel,
                FileFingerprint {
                    size: meta.len(),
                    mtime_ns,
                    sha256: sha256_hex(&bytes),
                },
            );
        }
    }
    Ok(())
}

fn should_skip_snapshot_rel(rel: &str) -> bool {
    rel == ".git"
        || rel.starts_with(".git/")
        || rel == "target"
        || rel.starts_with("target/")
        || rel == "node_modules"
        || rel.starts_with("node_modules/")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteAllowlistVerdict {
    pub changed_paths: Vec<String>,
    pub protected_swarmoo_violations: Vec<String>,
    pub allowlist_violations: Vec<String>,
}

impl WriteAllowlistVerdict {
    pub fn is_ok(&self) -> bool {
        self.protected_swarmoo_violations.is_empty() && self.allowlist_violations.is_empty()
    }
}

/// Checks changed paths against `allowlist` while unconditionally forbidding any
/// modification under `.swarmoo/**` even when `allowlist` is empty or `["**"]`.
pub fn check_changed_paths_allowlist(
    changed_paths: &[String],
    allowlist: &[String],
) -> WriteAllowlistVerdict {
    let mut protected_swarmoo_violations = Vec::new();
    let mut allowlist_violations = Vec::new();
    let normalized_allow: Vec<String> = allowlist
        .iter()
        .map(|p| normalize_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();

    for raw in changed_paths {
        let rel = normalize_rel_path(raw);
        if rel == ".swarmoo" || rel.starts_with(".swarmoo/") {
            protected_swarmoo_violations.push(rel);
            continue;
        }
        if !normalized_allow.is_empty() && !normalized_allow.iter().any(|pat| glob_match(pat, &rel))
        {
            allowlist_violations.push(rel);
        }
    }

    WriteAllowlistVerdict {
        changed_paths: changed_paths.to_vec(),
        protected_swarmoo_violations,
        allowlist_violations,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetAuditOutcome {
    pub passed: bool,
    pub results: Vec<RatchetResult>,
    pub untrusted_skill_id: Option<String>,
    pub protected_swarmoo_violation: bool,
    pub allowlist_violations: Vec<String>,
}

#[derive(Clone)]
pub struct RatchetExecutor {
    runner: Arc<dyn RatchetRunner>,
    swarmoo_home: PathBuf,
}

impl RatchetExecutor {
    pub fn new(runner: Arc<dyn RatchetRunner>, swarmoo_home: PathBuf) -> Self {
        Self {
            runner,
            swarmoo_home,
        }
    }

    pub(crate) fn runner(&self) -> &Arc<dyn RatchetRunner> {
        &self.runner
    }

    /// Scans both command/arg paths and shell command strings for references to
    /// `.swarmoo/skills/<id>/scripts` or `<swarmoo_home>/skills/<id>/scripts`.
    /// Returns `Some(skill_id)` (fail-closed) when any referenced script is untrusted
    /// or its live `scripts_tree_sha256` mismatches the approved digest.
    pub fn check_untrusted_skill_script(
        &self,
        ratchet: &RatchetSpec,
        exec_cwd: &Path,
        primary_repo: &Path,
        trust_map: &SkillScriptTrustMap,
    ) -> Option<String> {
        let home_variants = canonical_variants(&self.swarmoo_home);
        let mut texts = Vec::with_capacity(1 + ratchet.args.len());
        texts.push(ratchet.command.as_str());
        for arg in &ratchet.args {
            texts.push(arg.as_str());
        }

        for text in texts {
            for (skill_id, layer) in extract_skill_script_refs(text, &home_variants) {
                let scripts_dir = match layer {
                    AssetLayer::Project => {
                        let primary_dir = primary_repo
                            .join(".swarmoo/skills")
                            .join(&skill_id)
                            .join("scripts");
                        if primary_dir.exists() {
                            primary_dir
                        } else {
                            exec_cwd
                                .join(".swarmoo/skills")
                                .join(&skill_id)
                                .join("scripts")
                        }
                    }
                    AssetLayer::Global => self.swarmoo_home.join("skills").join(&skill_id).join("scripts"),
                    AssetLayer::Builtin => continue,
                };
                if !is_skill_scripts_trusted(&skill_id, layer, &scripts_dir, trust_map) {
                    return Some(skill_id);
                }
            }
        }
        None
    }

    pub async fn execute_bundle_ratchets(
        &self,
        bundle: &ResolvedCapabilityBundle,
        worktree_path: &Path,
        primary_repo: &Path,
        allowlist: &[String],
        pre_snapshot: Option<&FileSnapshot>,
        trust_map: &SkillScriptTrustMap,
    ) -> RatchetAuditOutcome {
        let mut results = Vec::new();

        // 1. Pre-ratchet write_allowlist + unconditional .swarmoo/** protection.
        if let Some(fail) = verify_tree_allowlist(worktree_path, primary_repo, allowlist, pre_snapshot) {
            let protected = fail.ratchet_id == PROTECTED_SWARMOO_RATCHET_ID;
            let allowlist_violations = fail.violations;
            results.push(fail.result);
            return RatchetAuditOutcome {
                passed: false,
                results,
                untrusted_skill_id: None,
                protected_swarmoo_violation: protected,
                allowlist_violations,
            };
        }

        // 2. Fail-closed untrusted skill script gate over frozen bundle.ratchets only.
        for ratchet in &bundle.ratchets {
            let exec_cwd = match resolve_working_subdir(worktree_path, ratchet.working_subdir.as_deref()) {
                Ok(dir) => dir,
                Err(msg) => {
                    results.push(RatchetResult {
                        ratchet_id: ratchet.id.clone(),
                        command: format_command(ratchet),
                        exit_code: -1,
                        timed_out: false,
                        duration_ms: 0,
                        summary: msg,
                        verified_by_daemon: true,
                    });
                    return RatchetAuditOutcome {
                        passed: false,
                        results,
                        untrusted_skill_id: None,
                        protected_swarmoo_violation: false,
                        allowlist_violations: Vec::new(),
                    };
                }
            };

            if let Some(skill_id) =
                self.check_untrusted_skill_script(ratchet, &exec_cwd, primary_repo, trust_map)
            {
                results.push(RatchetResult {
                    ratchet_id: UNTRUSTED_SKILL_SCRIPT_RATCHET_ID.to_string(),
                    command: format_command(ratchet),
                    exit_code: -1,
                    timed_out: false,
                    duration_ms: 0,
                    summary: format!(
                        "blocked untrusted or digest-mismatched skill script for '{skill_id}'"
                    ),
                    verified_by_daemon: true,
                });
                return RatchetAuditOutcome {
                    passed: false,
                    results,
                    untrusted_skill_id: Some(skill_id),
                    protected_swarmoo_violation: false,
                    allowlist_violations: Vec::new(),
                };
            }
        }

        // 3. Execute frozen ratchets sequentially inside worktree.
        for ratchet in &bundle.ratchets {
            let exec_cwd =
                resolve_working_subdir(worktree_path, ratchet.working_subdir.as_deref())
                    .unwrap_or_else(|_| worktree_path.to_path_buf());
            let timeout = Duration::from_secs(ratchet.timeout_secs.max(1));
            let res = self
                .runner
                .run_ratchet(RatchetExecReq {
                    ratchet: ratchet.clone(),
                    cwd: exec_cwd,
                    timeout,
                })
                .await;
            let ok = res.exit_code == 0 && !res.timed_out;
            results.push(res);
            if !ok {
                return RatchetAuditOutcome {
                    passed: false,
                    results,
                    untrusted_skill_id: None,
                    protected_swarmoo_violation: false,
                    allowlist_violations: Vec::new(),
                };
            }
        }

        // 4. Post-ratchet write_allowlist + .swarmoo/** protection.
        if let Some(fail) = verify_tree_allowlist(worktree_path, primary_repo, allowlist, pre_snapshot) {
            let protected = fail.ratchet_id == PROTECTED_SWARMOO_RATCHET_ID;
            let allowlist_violations = fail.violations;
            results.push(fail.result);
            return RatchetAuditOutcome {
                passed: false,
                results,
                untrusted_skill_id: None,
                protected_swarmoo_violation: protected,
                allowlist_violations,
            };
        }

        RatchetAuditOutcome {
            passed: true,
            results,
            untrusted_skill_id: None,
            protected_swarmoo_violation: false,
            allowlist_violations: Vec::new(),
        }
    }
}

struct AllowlistFailure {
    ratchet_id: &'static str,
    violations: Vec<String>,
    result: RatchetResult,
}

pub(crate) fn find_swarmoo_symlink(worktree_path: &Path) -> Option<String> {
    let root = worktree_path.join(".swarmoo");
    let root_meta = match fs::symlink_metadata(&root) {
        Ok(m) => m,
        Err(_) => return None,
    };
    if root_meta.file_type().is_symlink() {
        return Some(".swarmoo".into());
    }
    if !root_meta.file_type().is_dir() {
        return None;
    }
    fn walk(worktree_path: &Path, dir: &Path) -> Option<String> {
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                return Some(
                    p.strip_prefix(worktree_path)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
            if meta.file_type().is_dir()
                && let Some(found) = walk(worktree_path, &p)
            {
                return Some(found);
            }
        }
        None
    }
    walk(worktree_path, &root)
}

fn verify_tree_allowlist(
    worktree_path: &Path,
    primary_repo: &Path,
    allowlist: &[String],
    pre_snapshot: Option<&FileSnapshot>,
) -> Option<AllowlistFailure> {
    if let Some(sym_rel) = find_swarmoo_symlink(worktree_path) {
        return Some(AllowlistFailure {
            ratchet_id: PROTECTED_SWARMOO_RATCHET_ID,
            result: RatchetResult {
                ratchet_id: PROTECTED_SWARMOO_RATCHET_ID.to_string(),
                command: "check_write_allowlist".into(),
                exit_code: -1,
                timed_out: false,
                duration_ms: 0,
                summary: format!("symlink detected under protected .swarmoo/** path: {sym_rel}"),
                verified_by_daemon: true,
            },
            violations: vec![sym_rel],
        });
    }

    let changed = match pre_snapshot {
        Some(before) => match FileSnapshot::capture(worktree_path) {
            Ok(after) => before.diff_changed_files(&after),
            Err(err) => {
                return Some(AllowlistFailure {
                    ratchet_id: WRITE_ALLOWLIST_RATCHET_ID,
                    violations: vec![],
                    result: RatchetResult {
                        ratchet_id: WRITE_ALLOWLIST_RATCHET_ID.to_string(),
                        command: "snapshot_diff".into(),
                        exit_code: -1,
                        timed_out: false,
                        duration_ms: 0,
                        summary: format!("failed to capture post-run snapshot: {err}"),
                        verified_by_daemon: true,
                    },
                });
            }
        },
        None => {
            let base_ref = if worktree_path != primary_repo {
                swarmoo_worktree::run_git(Some(primary_repo), &["rev-parse", "--verify", "HEAD"])
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            match worktree_changed_files(worktree_path, base_ref.as_deref()) {
                Ok(files) => files,
                Err(err) => {
                    return Some(AllowlistFailure {
                        ratchet_id: WRITE_ALLOWLIST_RATCHET_ID,
                        violations: vec![],
                        result: RatchetResult {
                            ratchet_id: WRITE_ALLOWLIST_RATCHET_ID.to_string(),
                            command: "git_diff".into(),
                            exit_code: -1,
                            timed_out: false,
                            duration_ms: 0,
                            summary: format!("failed to inspect git changed files: {err}"),
                            verified_by_daemon: true,
                        },
                    });
                }
            }
        }
    };

    let verdict = check_changed_paths_allowlist(&changed, allowlist);
    if !verdict.protected_swarmoo_violations.is_empty() {
        let violations = verdict.protected_swarmoo_violations;
        return Some(AllowlistFailure {
            ratchet_id: PROTECTED_SWARMOO_RATCHET_ID,
            result: RatchetResult {
                ratchet_id: PROTECTED_SWARMOO_RATCHET_ID.to_string(),
                command: "check_write_allowlist".into(),
                exit_code: -1,
                timed_out: false,
                duration_ms: 0,
                summary: format!(
                    "protected .swarmoo/** paths modified: {}",
                    violations.join(", ")
                ),
                verified_by_daemon: true,
            },
            violations,
        });
    }
    if !verdict.allowlist_violations.is_empty() {
        let violations = verdict.allowlist_violations;
        return Some(AllowlistFailure {
            ratchet_id: WRITE_ALLOWLIST_RATCHET_ID,
            result: RatchetResult {
                ratchet_id: WRITE_ALLOWLIST_RATCHET_ID.to_string(),
                command: "check_write_allowlist".into(),
                exit_code: -1,
                timed_out: false,
                duration_ms: 0,
                summary: format!(
                    "out-of-allowlist files modified: {}",
                    violations.join(", ")
                ),
                verified_by_daemon: true,
            },
            violations,
        });
    }
    None
}

fn resolve_working_subdir(worktree: &Path, subdir: Option<&str>) -> Result<PathBuf, String> {
    let Some(raw) = subdir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(worktree.to_path_buf());
    };
    let path = Path::new(raw);
    if path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(format!("invalid ratchet working_subdir: {raw}"));
    }
    Ok(worktree.join(path))
}

fn canonical_variants(path: &Path) -> Vec<String> {
    let mut out = vec![path.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string()];
    if let Ok(canon) = fs::canonicalize(path) {
        let s = canon.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn extract_skill_script_refs(text: &str, home_variants: &[String]) -> Vec<(String, AssetLayer)> {
    let normalized = text.replace('\\', "/");
    let mut refs = Vec::new();

    // Match project-relative or absolute `.swarmoo/skills/<id>/scripts`.
    let mut search = normalized.as_str();
    while let Some(pos) = search.find(".swarmoo/skills/") {
        let after = &search[pos + ".swarmoo/skills/".len()..];
        if let Some(id) = parse_skill_id_before_scripts(after) {
            let prefix = &normalized[..normalized.len() - search.len() + pos + ".swarmoo".len()];
            let is_global = home_variants
                .iter()
                .any(|hv| prefix == hv.as_str() || prefix.ends_with(hv.as_str()));
            let layer = if is_global {
                AssetLayer::Global
            } else {
                AssetLayer::Project
            };
            refs.push((id, layer));
        }
        search = after;
    }

    // Match custom `$SWARMOO_HOME/skills/<id>/scripts` or explicit `<swarmoo_home>/skills/<id>/scripts`.
    for home in home_variants {
        let needle = format!("{home}/skills/");
        let mut cur = normalized.as_str();
        while let Some(pos) = cur.find(&needle) {
            let after = &cur[pos + needle.len()..];
            if let Some(id) = parse_skill_id_before_scripts(after) {
                refs.push((id, AssetLayer::Global));
            }
            cur = after;
        }
    }
    for env_needle in ["$SWARMOO_HOME/skills/", "${SWARMOO_HOME}/skills/"] {
        let mut env_cur = normalized.as_str();
        while let Some(pos) = env_cur.find(env_needle) {
            let after = &env_cur[pos + env_needle.len()..];
            if let Some(id) = parse_skill_id_before_scripts(after) {
                refs.push((id, AssetLayer::Global));
            }
            env_cur = after;
        }
    }

    refs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    refs.dedup();
    refs
}

fn parse_skill_id_before_scripts(after_skills_slash: &str) -> Option<String> {
    let (id, rest) = after_skills_slash.split_once('/')?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return None;
    }
    if rest == "scripts" || rest.starts_with("scripts/") || rest.starts_with("scripts ") {
        Some(id.to_string())
    } else {
        None
    }
}

fn is_skill_scripts_trusted(
    skill_id: &str,
    layer: AssetLayer,
    scripts_dir: &Path,
    trust_map: &SkillScriptTrustMap,
) -> bool {
    let Some(entry) = trust_map.get(&(skill_id.to_string(), layer)) else {
        return false;
    };
    if !entry.trusted {
        return false;
    }
    let Ok(Some(live_sha)) = compute_scripts_tree_sha256(scripts_dir) else {
        return false;
    };
    live_sha == entry.scripts_tree_sha256
}

/// Computes the exact same `scripts_tree_sha256` format as `swarmoo-capabilities`:
/// sorted `("scripts/<rel>", sha256)` pairs hashed as `"{rel}\0{sha}\n"`.
pub fn compute_scripts_tree_sha256(scripts_dir: &Path) -> io::Result<Option<String>> {
    if !scripts_dir.is_dir() {
        return Ok(None);
    }
    let mut pairs = Vec::new();
    collect_script_hashes(scripts_dir, scripts_dir, &mut pairs)?;
    if pairs.is_empty() {
        return Ok(None);
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (rel, sha) in pairs {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(sha.as_bytes());
        hasher.update(b"\n");
    }
    Ok(Some(hex_encode(&hasher.finalize())))
}

fn collect_script_hashes(
    base: &Path,
    dir: &Path,
    out: &mut Vec<(String, String)>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("symlink forbidden in scripts dir: {}", path.display()),
            ));
        }
        if meta.file_type().is_dir() {
            collect_script_hashes(base, &path, out)?;
        } else if meta.file_type().is_file() {
            let rel_inner = path
                .strip_prefix(base)
                .map_err(|e| io::Error::other(e.to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            let rel = format!("scripts/{rel_inner}");
            let bytes = fs::read(&path)?;
            out.push((rel, sha256_hex(&bytes)));
        }
    }
    Ok(())
}

pub(crate) fn format_ratchet_command(ratchet: &RatchetSpec) -> String {
    format_command(ratchet)
}

fn format_command(ratchet: &RatchetSpec) -> String {
    if ratchet.args.is_empty() {
        ratchet.command.clone()
    } else {
        format!("{} {}", ratchet.command, ratchet.args.join(" "))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn tail_utf8(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes).trim().to_string();
    }
    let start = bytes.len() - max_bytes;
    let slice = &bytes[start..];
    // Advance past any UTF-8 continuation bytes so we never split a multi-byte char.
    let valid_start = slice
        .iter()
        .position(|&b| (b & 0b1100_0000) != 0b1000_0000)
        .unwrap_or(0);
    String::from_utf8_lossy(&slice[valid_start..]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use swarmoo_core::{EnforcedRunPolicy, ModelSlot, RiskLane};
    use tempfile::tempdir;

    fn sample_bundle(ratchets: Vec<RatchetSpec>) -> ResolvedCapabilityBundle {
        ResolvedCapabilityBundle {
            bundle_hash: "0".repeat(64),
            prompt_id: "worker".into(),
            prompt_version: 1,
            prompt_layer: AssetLayer::Builtin,
            prompt_body: "body".into(),
            always_skills: vec![],
            on_demand_skills: vec![],
            effective_lane: RiskLane::Standard,
            ratchets,
            policy: EnforcedRunPolicy {
                model_slot: ModelSlot::Coder,
                read_only: false,
                allowed_swarmoo_tools: vec![],
            },
        }
    }

    #[tokio::test]
    async fn untrusted_relative_and_absolute_skill_scripts_are_blocked_and_trusted_allowed() {
        let dir = tempdir().unwrap();
        let home = dir.path().join("home/.swarmoo");
        let repo = dir.path().join("repo");
        let proj_scripts = repo.join(".swarmoo/skills/my-skill/scripts");
        let glob_scripts = home.join("skills/glob-skill/scripts");
        fs::create_dir_all(&proj_scripts).unwrap();
        fs::create_dir_all(&glob_scripts).unwrap();
        fs::write(proj_scripts.join("check.sh"), "echo ok\n").unwrap();
        fs::write(glob_scripts.join("audit.py"), "print('ok')\n").unwrap();
        fs::write(repo.join("src.rs"), "fn main() {}\n").unwrap();

        let proj_sha = compute_scripts_tree_sha256(&proj_scripts).unwrap().unwrap();
        let glob_sha = compute_scripts_tree_sha256(&glob_scripts).unwrap().unwrap();

        let runner = Arc::new(ScriptedRatchetRunner::new());
        let executor = RatchetExecutor::new(runner.clone(), home.clone());
        let snap = FileSnapshot::capture(&repo).unwrap();

        // 1. Relative project skill script without trust entry is rejected.
        let rel_bundle = sample_bundle(vec![RatchetSpec {
            id: "r-rel".into(),
            command: "sh".into(),
            args: vec!["-c".into(), ".swarmoo/skills/my-skill/scripts/check.sh".into()],
            timeout_secs: 10,
            working_subdir: None,
        }]);
        let res = executor
            .execute_bundle_ratchets(
                &rel_bundle,
                &repo,
                &repo,
                &["src.rs".into()],
                Some(&snap),
                &SkillScriptTrustMap::new(),
            )
            .await;
        assert!(!res.passed);
        assert_eq!(res.untrusted_skill_id.as_deref(), Some("my-skill"));
        assert!(runner.captured_requests().is_empty());

        // 2. Absolute global skill script with wrong digest is rejected.
        let abs_bundle = sample_bundle(vec![RatchetSpec {
            id: "r-abs".into(),
            command: "python3".into(),
            args: vec![glob_scripts.join("audit.py").to_string_lossy().into_owned()],
            timeout_secs: 10,
            working_subdir: None,
        }]);
        let mut stale_trust = SkillScriptTrustMap::new();
        stale_trust.insert(
            ("glob-skill".into(), AssetLayer::Global),
            SkillScriptTrustEntry {
                trusted: true,
                scripts_tree_sha256: "f".repeat(64),
            },
        );
        let res = executor
            .execute_bundle_ratchets(
                &abs_bundle,
                &repo,
                &repo,
                &["src.rs".into()],
                Some(&snap),
                &stale_trust,
            )
            .await;
        assert!(!res.passed);
        assert_eq!(res.untrusted_skill_id.as_deref(), Some("glob-skill"));
        assert!(runner.captured_requests().is_empty());

        // 3. Matching trusted digests allow both ratchets to run.
        let mut valid_trust = SkillScriptTrustMap::new();
        valid_trust.insert(
            ("my-skill".into(), AssetLayer::Project),
            SkillScriptTrustEntry {
                trusted: true,
                scripts_tree_sha256: proj_sha,
            },
        );
        valid_trust.insert(
            ("glob-skill".into(), AssetLayer::Global),
            SkillScriptTrustEntry {
                trusted: true,
                scripts_tree_sha256: glob_sha,
            },
        );
        let combined = sample_bundle(vec![
            rel_bundle.ratchets[0].clone(),
            abs_bundle.ratchets[0].clone(),
        ]);
        let res = executor
            .execute_bundle_ratchets(
                &combined,
                &repo,
                &repo,
                &["src.rs".into()],
                Some(&snap),
                &valid_trust,
            )
            .await;
        assert!(res.passed);
        assert_eq!(runner.captured_requests().len(), 2);
    }

    #[tokio::test]
    async fn non_git_snapshot_enforces_write_allowlist_and_swarmoo_tampering_protection() {
        let dir = tempdir().unwrap();
        let home = dir.path().join("home/.swarmoo");
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(repo.join(".swarmoo")).unwrap();
        fs::write(repo.join("src/a.rs"), "v1\n").unwrap();
        fs::write(repo.join(".swarmoo/ratchets.yaml"), "ratchets: []\n").unwrap();

        let snap = FileSnapshot::capture(&repo).unwrap();
        let runner = Arc::new(ScriptedRatchetRunner::new());
        let executor = RatchetExecutor::new(runner, home);
        let bundle = sample_bundle(vec![]);

        // Allowed change succeeds.
        fs::write(repo.join("src/a.rs"), "v2\n").unwrap();
        let ok = executor
            .execute_bundle_ratchets(
                &bundle,
                &repo,
                &repo,
                &["src/**".into()],
                Some(&snap),
                &SkillScriptTrustMap::new(),
            )
            .await;
        assert!(ok.passed);

        // Out-of-allowlist modification fails.
        fs::write(repo.join("README.md"), "oops\n").unwrap();
        let out = executor
            .execute_bundle_ratchets(
                &bundle,
                &repo,
                &repo,
                &["src/**".into()],
                Some(&snap),
                &SkillScriptTrustMap::new(),
            )
            .await;
        assert!(!out.passed);
        assert_eq!(out.allowlist_violations, vec!["README.md"]);
        fs::remove_file(repo.join("README.md")).unwrap();

        // .swarmoo/** tampering is rejected even with empty / wildcard ["**"] allowlist.
        fs::write(repo.join(".swarmoo/ratchets.yaml"), "ratchets: evil\n").unwrap();
        let tampered = executor
            .execute_bundle_ratchets(
                &bundle,
                &repo,
                &repo,
                &["**".into()],
                Some(&snap),
                &SkillScriptTrustMap::new(),
            )
            .await;
        assert!(!tampered.passed);
        assert!(tampered.protected_swarmoo_violation);
        assert_eq!(tampered.results[0].ratchet_id, PROTECTED_SWARMOO_RATCHET_ID);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_ratchet_runner_kills_command_on_timeout() {
        let dir = tempdir().unwrap();
        let runner = NativeRatchetRunner;
        let started = Instant::now();
        let res = runner
            .run_ratchet(RatchetExecReq {
                ratchet: RatchetSpec {
                    id: "slow".into(),
                    command: "sh".into(),
                    args: vec!["-c".into(), "echo starting; sleep 30".into()],
                    timeout_secs: 1,
                    working_subdir: None,
                },
                cwd: dir.path().to_path_buf(),
                timeout: Duration::from_millis(300),
            })
            .await;
        assert!(res.timed_out);
        assert_eq!(res.exit_code, -1);
        assert!(res.verified_by_daemon);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
