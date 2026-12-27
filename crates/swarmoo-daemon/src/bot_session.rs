use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use swarmoo_capabilities::{CapabilityLibrary, ResolveBundleRequest};
use swarmoo_cli_adapter::{
    CliCapabilities, DeliveryPlan, PromptTracker, StateDetector, is_state_deliverable,
    plan_injection,
};
use swarmoo_core::{Bot, BotRole, BotState, CustomLlmApiConfig, EngineKind, IpcEvent};
use swarmoo_memory::compile_hot_memory_from_store;
use swarmoo_quota::{AccountCandidate, CustomSummarizerClient, ProbeEnv, SummarizeOutcome};
use swarmoo_store::SwarmooStore;
use swarmoo_vt::Terminal;
use swarmoo_worktree::safe_git_command;

use crate::pty_backend::PtySession;
use crate::service::AntiSleepController;

pub(crate) const DEFAULT_SCROLLBACK: usize = 10_000;
pub(crate) const DEFAULT_COLS: u16 = 120;
pub(crate) const DEFAULT_ROWS: u16 = 36;

pub(crate) struct BotRuntime {
    pub(crate) session_id: u64,
    pub(crate) session: Arc<dyn PtySession>,
    pub(crate) terminal: Terminal,
    pub(crate) detector: StateDetector,
    pub(crate) seq: u64,
    pub(crate) last_state: BotState,
    pub(crate) pending_handoff_reason: Option<String>,
    pub(crate) estimated_tokens: usize,
    pub(crate) last_turn_screen_chars: usize,
    pub(crate) turns: u32,
    pub(crate) last_progress_ts: i64,
    pub(crate) read_only: bool,
    pub(crate) inhibiting: bool,
    pub(crate) branch: Option<String>,
    pub(crate) worktree_path: Option<PathBuf>,
    pub(crate) primary_repo: Option<PathBuf>,
    pub(crate) capabilities: CliCapabilities,
    pub(crate) needs_context_prefix: bool,
    pub(crate) boot_ready: bool,
    pub(crate) spawned_at: Instant,
    pub(crate) delivery_inflight_until: Option<Instant>,
    pub(crate) prompt_tracker: PromptTracker,
}

impl BotRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: u64,
        session: Arc<dyn PtySession>,
        engine: EngineKind,
        last_state: BotState,
        read_only: bool,
        capabilities: CliCapabilities,
        cold_boot_wait: bool,
        branch: Option<String>,
        worktree_path: Option<PathBuf>,
        primary_repo: Option<PathBuf>,
        now_ts: i64,
    ) -> Self {
        Self {
            session_id,
            session,
            terminal: Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, DEFAULT_SCROLLBACK),
            detector: StateDetector::new(engine),
            seq: 0,
            last_state,
            pending_handoff_reason: None,
            estimated_tokens: 0,
            last_turn_screen_chars: 0,
            turns: 0,
            last_progress_ts: now_ts,
            read_only,
            inhibiting: true,
            branch,
            worktree_path,
            primary_repo,
            capabilities,
            needs_context_prefix: !capabilities.native_hot_memory,
            boot_ready: !cold_boot_wait,
            spawned_at: Instant::now(),
            delivery_inflight_until: None,
            prompt_tracker: PromptTracker::default(),
        }
    }

    pub(crate) fn is_boot_ready(&self, timeout: Duration) -> bool {
        self.boot_ready || self.spawned_at.elapsed() >= timeout
    }

    pub(crate) fn is_ready_for_delivery(&self, boot_timeout: Duration) -> bool {
        self.session_id != 0
            && self.is_boot_ready(boot_timeout)
            && is_state_deliverable(self.last_state)
            && self
                .delivery_inflight_until
                .is_none_or(|until| Instant::now() >= until)
    }

    pub(crate) fn account_terminal_progress(&mut self, prev_state: BotState, next_state: BotState) {
        let scroll_chars = self.terminal.drain_committed_scrollback_chars();
        if scroll_chars > 0 {
            self.estimated_tokens = self
                .estimated_tokens
                .saturating_add(scroll_chars.div_ceil(4));
        }
        let was_active = matches!(
            prev_state,
            BotState::Thinking
                | BotState::Coding
                | BotState::Running
                | BotState::Reviewing
                | BotState::Communicating
        );
        if was_active && next_state == BotState::Idle {
            self.delivery_inflight_until = None;
            self.account_active_screen_delta();
        }
    }

    pub(crate) fn account_active_screen_delta(&mut self) {
        let active_chars = self
            .terminal
            .format_plain_active_screen()
            .trim()
            .chars()
            .count();
        let delta = active_chars.saturating_sub(self.last_turn_screen_chars);
        if delta > 0 {
            self.estimated_tokens = self.estimated_tokens.saturating_add(delta.div_ceil(4));
        }
        self.last_turn_screen_chars = active_chars;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliverOutcome {
    Delivered,
    DeferredWaitingHuman,
    DeferredBusy,
    NoSession,
}

pub(crate) fn role_prompt_name(role: BotRole) -> &'static str {
    match role {
        BotRole::Admin => "admin",
        BotRole::Planner => "planner",
        BotRole::Reviewer => "reviewer",
        BotRole::Worker => "worker",
    }
}

pub(crate) fn release_inhibition(rt: &mut BotRuntime, anti_sleep: &AntiSleepController) {
    if rt.inhibiting {
        rt.inhibiting = false;
        anti_sleep.release();
    }
}

/// Restores the checked-out Git branch of an existing Worktree across daemon restarts.
pub(crate) fn detect_worktree_branch(worktree_path: &Path) -> Option<String> {
    let out = safe_git_command(Some(worktree_path))
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() || name == "HEAD" {
        None
    } else {
        Some(name)
    }
}

/// Discovers backup account/engine handoff candidates from the configured `ProbeEnv` roots.
pub(crate) fn discover_handoff_candidates(
    probe_env: &dyn ProbeEnv,
    current_engine: EngineKind,
    current_profile: Option<&str>,
) -> Vec<AccountCandidate> {
    let roots = probe_env.quota_roots();
    let mut candidates = Vec::new();

    for dir in &roots.codex_homes {
        let profile = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        if current_engine == EngineKind::Codex && profile.as_deref() == current_profile {
            continue;
        }
        candidates.push(AccountCandidate {
            engine: EngineKind::Codex,
            account_profile: profile,
            config_dir: Some(dir.clone()),
            cost_rank: 1,
        });
    }

    for dir in &roots.claude_config_dirs {
        let profile = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        if current_engine == EngineKind::ClaudeCode && profile.as_deref() == current_profile {
            continue;
        }
        candidates.push(AccountCandidate {
            engine: EngineKind::ClaudeCode,
            account_profile: profile,
            config_dir: Some(dir.clone()),
            cost_rank: 2,
        });
    }

    // Peer Tier-1 engines as fallback when no alternate same-engine account root is registered.
    for (rank, eng) in [
        (3u32, EngineKind::Codex),
        (4u32, EngineKind::ClaudeCode),
        (5u32, EngineKind::Agy),
    ] {
        if eng != current_engine && !candidates.iter().any(|c| c.engine == eng) {
            candidates.push(AccountCandidate {
                engine: eng,
                account_profile: None,
                config_dir: None,
                cost_rank: rank,
            });
        }
    }

    candidates
}

/// Compiles 5-priority Hot Memory via `CapabilityLibrary` (YAML frontmatter stripped),
/// persists the full packet to `<profile_dir>/hot_context.md`, and returns it for native
/// CLI system-prompt injection (`--append-system-prompt` / `developer_instructions`).
pub(crate) fn materialize_hot_context_full(
    store: &SwarmooStore,
    capabilities: &CapabilityLibrary,
    project_repo: Option<&Path>,
    profile_dir: &Path,
    bot: &Bot,
    hot_token_budget: usize,
) -> String {
    let bindings = store
        .list_capability_bindings(Some(&bot.project_id))
        .unwrap_or_default();
    let req = ResolveBundleRequest {
        project_id: &bot.project_id,
        project_repo,
        bindings: &bindings,
        role: bot.role,
        worker_role: None,
        bot_id: Some(&bot.id),
        task: None,
        explicit_model_slot: Some(bot.model_slot),
    };
    let full = match capabilities.resolve_bundle(&req) {
        Ok(bundle) => compile_hot_memory_from_store(
            store,
            &bot.project_id,
            &bundle,
            vec![format!("Bot: {} ({:?})", bot.nickname, bot.role)],
            hot_token_budget.max(1),
        )
        .unwrap_or(bundle.prompt_body),
        Err(_) => capabilities
            .get_asset(
                swarmoo_core::CapabilityKind::Prompt,
                role_prompt_name(bot.role),
                project_repo,
                swarmoo_core::VersionPin::Latest,
            )
            .map(|a| match a {
                swarmoo_core::CapabilityAsset::Prompt(p) => p.stripped_body,
                _ => String::new(),
            })
            .unwrap_or_default(),
    };
    let _ = std::fs::create_dir_all(profile_dir);
    let hot_path = profile_dir.join("hot_context.md");
    let _ = std::fs::write(&hot_path, &full);
    full
}

/// Compiles 5-priority Hot Memory, persists `<profile_dir>/hot_context.md`, and returns a
/// compact PTY bootstrap snippet bounded under macOS's 1024-byte `MAX_CANON` buffer.
pub(crate) fn materialize_hot_context_for_bot(
    store: &SwarmooStore,
    capabilities: &CapabilityLibrary,
    project_repo: Option<&Path>,
    profile_dir: &Path,
    bot: &Bot,
    hot_token_budget: usize,
) -> String {
    let full = materialize_hot_context_full(
        store,
        capabilities,
        project_repo,
        profile_dir,
        bot,
        hot_token_budget,
    );
    let hot_path = profile_dir.join("hot_context.md");

    let mut compact_parts = Vec::new();
    for section in [
        "## Assignment & Project Constraints",
        "## Active Blackboard Pointers",
    ] {
        if let Some(start) = full.find(section) {
            let tail = &full[start..];
            let end = tail[section.len()..]
                .find("\n\n## ")
                .map(|idx| section.len() + idx)
                .unwrap_or(tail.len());
            compact_parts.push(tail[..end].trim());
        }
    }
    let head: String = compact_parts.join("\n\n").chars().take(380).collect();
    if head.trim().is_empty() {
        format!("Hot Memory: {}", hot_path.display())
    } else {
        format!("{head}\nFull Hot Memory: {}", hot_path.display())
    }
}

/// Optionally enriches a rotation `handoff.md` using the user's configured `custom_llm_api`,
/// falling back transparently to the deterministic local handoff when disabled or on failure.
pub(crate) async fn maybe_summarize_handoff(
    summarizer: Option<&CustomSummarizerClient>,
    cfg: Option<&CustomLlmApiConfig>,
    fallback_md: String,
) -> String {
    let (Some(client), Some(api_cfg)) = (summarizer, cfg) else {
        return fallback_md;
    };
    let prompt = format!(
        "Condense the following handoff packet into a concise actionable checklist preserving all file paths and verified progress:\n\n{fallback_md}"
    );
    match client.summarize(Some(api_cfg), &prompt).await {
        Ok(SummarizeOutcome::Summary(summary)) if !summary.trim().is_empty() => {
            format!("{fallback_md}\n\n## Summary\n{}\n", summary.trim())
        }
        _ => fallback_md,
    }
}

/// Unified `WaitingHuman`-guarded, bracketed-paste + `submit_delay` + `\r` PTY delivery path
/// shared across initial Hot Memory injection, Scheduler wakes, rotation, and Hot Handoff.
pub(crate) async fn deliver_to_session(
    sessions: &Mutex<HashMap<String, BotRuntime>>,
    bot_id: &str,
    text: &str,
    submit_delay: Duration,
    count_turn: bool,
    post_delivery_grace: Duration,
) -> DeliverOutcome {
    let state = {
        let g = sessions.lock();
        match g.get(bot_id) {
            Some(rt) => rt.last_state,
            None => return DeliverOutcome::NoSession,
        }
    };

    match plan_injection(state, text) {
        DeliveryPlan::DeferredWaitingHuman => DeliverOutcome::DeferredWaitingHuman,
        DeliveryPlan::DeferredBusy => DeliverOutcome::DeferredBusy,
        DeliveryPlan::Ready {
            paste_bytes,
            submit_bytes,
            ..
        } => {
            let session_ref = {
                let g = sessions.lock();
                match g.get(bot_id) {
                    Some(rt) => Arc::clone(&rt.session),
                    None => return DeliverOutcome::NoSession,
                }
            };
            // Chunk writes under macOS's 1024-byte MAX_CANON line buffer so long
            // prompts never block or truncate inside a PTY.
            for (idx, chunk) in paste_bytes.chunks(512).enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if session_ref.write_all(chunk).is_err() {
                    return DeliverOutcome::NoSession;
                }
            }
            if !submit_delay.is_zero() {
                tokio::time::sleep(submit_delay).await;
            }
            if let Some(rt) = sessions.lock().get_mut(bot_id) {
                let _ = rt.session.write_all(&submit_bytes);
                if count_turn {
                    rt.turns += 1;
                    if !post_delivery_grace.is_zero() {
                        rt.delivery_inflight_until = Some(Instant::now() + post_delivery_grace);
                    }
                }
                rt.estimated_tokens = rt
                    .estimated_tokens
                    .saturating_add(swarmoo_memory::estimate_tokens(text));
            }
            DeliverOutcome::Delivered
        }
    }
}

/// Atomically swaps a rotated PTY session, resets `Terminal`, `StateDetector`, `last_state`,
/// error streak, and token counters, re-acquires anti-sleep, and returns the displaced old
/// session (to be dropped outside `sessions.lock()`) together with a fresh `PtySnapshot`.
pub(crate) fn reset_runtime_after_rotation(
    rt: &mut BotRuntime,
    bot: &Bot,
    new_session_id: u64,
    fresh_session: Arc<dyn PtySession>,
    capabilities: CliCapabilities,
    cold_boot_wait: bool,
    now_ts: i64,
    anti_sleep: &AntiSleepController,
) -> (Arc<dyn PtySession>, IpcEvent) {
    let old_session = std::mem::replace(&mut rt.session, fresh_session);
    rt.session_id = new_session_id;
    rt.terminal = Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, DEFAULT_SCROLLBACK);
    rt.detector = StateDetector::new(bot.engine);
    rt.seq = 0;
    rt.last_state = BotState::Idle;
    rt.pending_handoff_reason = None;
    rt.estimated_tokens = 0;
    rt.last_turn_screen_chars = 0;
    rt.turns = 0;
    rt.last_progress_ts = now_ts;
    rt.capabilities = capabilities;
    rt.needs_context_prefix = !capabilities.native_hot_memory;
    rt.boot_ready = !cold_boot_wait;
    rt.spawned_at = Instant::now();
    rt.delivery_inflight_until = None;
    rt.prompt_tracker.reset();
    if !rt.inhibiting {
        rt.inhibiting = true;
        anti_sleep.acquire();
    }
    let ev = IpcEvent::PtySnapshot {
        bot_id: bot.id.clone(),
        cols: DEFAULT_COLS,
        rows: DEFAULT_ROWS,
        vt_replay: rt.terminal.format_vt_replay(),
    };
    (old_session, ev)
}
