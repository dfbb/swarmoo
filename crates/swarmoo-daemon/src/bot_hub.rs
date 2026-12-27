use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use swarmoo_cli_adapter::{CliCapabilities, ProfileSpec, PromptTransition, build_launch_plan};
use swarmoo_core::{
    Bot, BotRole, BotSpawnSpec, BotState, EngineKind, InboxCategory, InboxItem, InboxNew,
    InboxScope, InboxStatus, IpcEvent, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER,
    Project, ProjectSpec, SafetyMode, SleepytokenTickResult, i18n,
};
use swarmoo_memory::{
    DEFAULT_ROTATION_THRESHOLD, HandoffInput, build_handoff_md, evaluate_rotation,
};
use swarmoo_pty::{PtyOutputMsg, PtySize, PtySpawnOpts};
use swarmoo_quota::{
    HandoffRequest, SleepytokenContext, collect_candidates, evaluate_trigger, needs_handoff,
    resolve_slot_for_engine, select_handoff,
};
use swarmoo_store::{CostLedgerEntry, EventNew, bot_namespace};
use swarmoo_vt::{OscEvent, Terminal};
use swarmoo_worktree::{
    DEFAULT_SHIM_TOOLS, WorktreeCreateOptions, WorkspaceConfig, bootstrap_workspace,
    build_shim_env, generate_shims, safe_git_command,
};
use uuid::Uuid;

use crate::bot_session::{
    BotRuntime, DEFAULT_COLS, DEFAULT_ROWS, deliver_to_session, detect_worktree_branch,
    discover_handoff_candidates, materialize_hot_context_for_bot, materialize_hot_context_full,
    maybe_summarize_handoff, release_inhibition, reset_runtime_after_rotation,
};
use crate::core::{DaemonCore, augmented_user_path, err_store};
use crate::pty_backend::PtySession;
use crate::scheduler::is_git_worktree_project;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotTerminalView {
    pub bot_id: String,
    pub nickname: String,
    pub engine: EngineKind,
    pub state: BotState,
    pub running: bool,
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub is_alt_screen: bool,
    pub scrollback_len: usize,
    pub screen: String,
    pub lines: Vec<String>,
    pub ansi_replay: String,
}

pub(crate) async fn restore_active_sessions(core: &Arc<DaemonCore>) {
    let Ok(bots) = core.store.list_bots(None) else {
        return;
    };
    for bot in bots {
        if matches!(bot.state, BotState::Done | BotState::Error) {
            continue;
        }
        let project = core.store.get_project(&bot.project_id).ok().flatten();
        let primary_repo = project.map(|p| p.primary_repo_path);
        let branch = bot
            .worktree_path
            .as_deref()
            .and_then(detect_worktree_branch);
        let _ = attach_runtime_session(
            core,
            &bot,
            bot.role.is_read_only(),
            bot.worktree_path.clone(),
            branch,
            primary_repo,
        );
    }
}

pub(crate) async fn upsert_project(
    core: &Arc<DaemonCore>,
    spec: ProjectSpec,
) -> Result<Project, (String, String)> {
    let id = spec
        .id
        .unwrap_or_else(|| format!("proj-{}", Uuid::new_v4().simple()));
    let project = Project {
        id: id.clone(),
        name: spec.name,
        primary_repo_path: spec.primary_repo_path,
        readonly_repos: spec.readonly_repos,
        safety_mode: spec.safety_mode,
        jrpg_theme: spec.jrpg_theme,
        template_source: spec.template_source,
        config_json: spec.config_json.unwrap_or_else(|| json!({})),
    };
    core.store
        .upsert_project(project.clone())
        .await
        .map_err(err_store)?;

    if spec.spawn_admin {
        let existing_admin = core
            .store
            .list_bots(Some(&id))
            .map_err(err_store)?
            .into_iter()
            .any(|b| b.role == BotRole::Admin);
        if !existing_admin {
            let _ = spawn_bot(
                core,
                BotSpawnSpec {
                    id: Some(format!("admin-{id}")),
                    project_id: id,
                    nickname: Some("Admin".into()),
                    avatar_id: Some("admin".into()),
                    engine: EngineKind::ClaudeCode,
                    role: BotRole::Admin,
                    model_slot: ModelSlot::Planner,
                    safety_mode: None,
                    account_profile: None,
                    mcp_enabled: true,
                    bare_profile: false,
                    worktree_slug: None,
                    branch: None,
                },
            )
            .await?;
        }
    }
    Ok(project)
}

pub(crate) async fn spawn_bot(
    core: &Arc<DaemonCore>,
    spec: BotSpawnSpec,
) -> Result<Bot, (String, String)> {
    spawn_bot_inner(core, spec, None, None).await
}

async fn spawn_bot_inner(
    core: &Arc<DaemonCore>,
    spec: BotSpawnSpec,
    existing_worktree_path: Option<PathBuf>,
    explicit_account_dir: Option<PathBuf>,
) -> Result<Bot, (String, String)> {
    let project = core
        .store
        .get_project(&spec.project_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("project not found: {}", spec.project_id),
            )
        })?;

    let id = spec
        .id
        .unwrap_or_else(|| format!("bot-{}", Uuid::new_v4().simple()));
    let locale = core.config.lock().locale;
    let existing_bots = core.store.list_bots(Some(&project.id)).unwrap_or_default();
    let nickname = spec
        .nickname
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| pick_unique_nickname(locale, &existing_bots));
    let bare_profile = spec.bare_profile;
    let read_only = spec.role.is_read_only();
    let tiering = core.effective_project_tiering(&project);
    let resolved = resolve_slot_for_engine(&tiering, spec.model_slot, spec.engine)
        .map_err(|e| ("tiering_denied".into(), e.to_string()))?;
    let model_opt = (!resolved.model.trim().is_empty()).then_some(resolved.model);
    let effort_opt = resolved.effort;

    let effective_slug = spec.worktree_slug.clone().or_else(|| {
        (existing_worktree_path.is_none()
            && spec.role.uses_worktree()
            && is_git_worktree_project(&project.primary_repo_path))
        .then(|| {
            let short: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(24)
                .collect();
            format!("wt-{short}")
        })
    });
    let (worktree_path, branch) = if let Some(existing_wt) = existing_worktree_path {
        (Some(existing_wt), spec.branch.clone())
    } else if let Some(slug) = effective_slug.as_deref()
        && is_git_worktree_project(&project.primary_repo_path)
    {
        let wt = core
            .worktrees
            .create(&WorktreeCreateOptions {
                project_id: project.id.clone(),
                slug: slug.to_string(),
                primary_repo: project.primary_repo_path.clone(),
                branch: spec.branch.clone(),
                base_ref: "HEAD".into(),
            })
            .map_err(|e| ("worktree_error".into(), e.to_string()))?;
        if let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&project.primary_repo_path) {
            let _ = bootstrap_workspace(&project.primary_repo_path, &wt.path, &ws_cfg);
        }
        (Some(wt.path), Some(wt.branch))
    } else {
        (None, spec.branch.clone())
    };

    let cwd = worktree_path
        .clone()
        .unwrap_or_else(|| project.primary_repo_path.clone());
    let bot = Bot {
        id: id.clone(),
        project_id: project.id.clone(),
        nickname,
        avatar_id: spec
            .avatar_id
            .unwrap_or_else(|| format!("{:?}", spec.role).to_lowercase()),
        engine: spec.engine,
        role: spec.role,
        model_slot: spec.model_slot,
        safety_mode: spec.safety_mode,
        account_profile: spec.account_profile,
        mcp_enabled: spec.mcp_enabled,
        state: BotState::Idle,
        worktree_path: worktree_path.clone(),
        bare_profile,
    };
    let account_source_dir = resolve_account_source_dir(
        core,
        bot.engine,
        bot.account_profile.as_deref(),
        explicit_account_dir,
    );
    let (session_id, session, capabilities) = spawn_pty_with_profile(
        core,
        &bot,
        &project.primary_repo_path,
        &cwd,
        read_only,
        account_source_dir,
        model_opt,
        effort_opt,
    )?;
    let cold_boot_wait = cold_boot_wait(core);
    let rt = BotRuntime::new(
        session_id,
        session,
        spec.engine,
        BotState::Idle,
        read_only,
        capabilities,
        cold_boot_wait,
        branch,
        worktree_path,
        Some(project.primary_repo_path),
        core.now_utc_ts(),
    );
    core.sessions.lock().insert(id.clone(), rt);
    core.anti_sleep.acquire();
    if let Err(err) = core.store.upsert_bot(bot.clone()).await {
        let removed = core.sessions.lock().remove(&id);
        if let Some(mut rt) = removed {
            let _ = rt.session.kill();
            release_inhibition(&mut rt, &core.anti_sleep);
        }
        return Err(err_store(err));
    }
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: id,
        state: BotState::Idle,
    });
    Ok(bot)
}

fn attach_runtime_session(
    core: &Arc<DaemonCore>,
    bot: &Bot,
    read_only: bool,
    worktree_path: Option<PathBuf>,
    branch: Option<String>,
    primary_repo: Option<PathBuf>,
) -> Result<(), (String, String)> {
    let cwd = worktree_path
        .clone()
        .or_else(|| primary_repo.clone())
        .unwrap_or_else(|| core.paths.home().to_path_buf());
    let project = core.store.get_project(&bot.project_id).ok().flatten();
    let project_repo = project
        .as_ref()
        .map(|p| p.primary_repo_path.as_path())
        .or(primary_repo.as_deref());
    let resolved = project.as_ref().and_then(|p| {
        resolve_slot_for_engine(&core.effective_project_tiering(p), bot.model_slot, bot.engine).ok()
    });
    let model = resolved.as_ref().map(|r| r.model.clone());
    let effort = resolved.and_then(|r| r.effort);
    let account_source_dir =
        resolve_account_source_dir(core, bot.engine, bot.account_profile.as_deref(), None);
    let (session_id, session, capabilities) = spawn_pty_with_profile(
        core,
        bot,
        project_repo.unwrap_or(&cwd),
        &cwd,
        read_only,
        account_source_dir,
        model,
        effort,
    )?;

    let cold_boot_wait = cold_boot_wait(core);
    let rt = BotRuntime::new(
        session_id,
        session,
        bot.engine,
        bot.state,
        read_only,
        capabilities,
        cold_boot_wait,
        branch,
        worktree_path,
        primary_repo,
        core.now_utc_ts(),
    );
    core.sessions.lock().insert(bot.id.clone(), rt);
    core.anti_sleep.acquire();
    Ok(())
}

fn cold_boot_wait(core: &DaemonCore) -> bool {
    core.pty_backend.requires_boot_readiness() && !core.options.boot_ready_timeout.is_zero()
}

#[allow(clippy::too_many_arguments)]
fn spawn_pty_with_profile(
    core: &Arc<DaemonCore>,
    bot: &Bot,
    project_repo: &Path,
    cwd: &Path,
    read_only: bool,
    account_source_dir: Option<PathBuf>,
    model: Option<String>,
    effort: Option<String>,
) -> Result<(u64, Arc<dyn PtySession>, CliCapabilities), (String, String)> {
    let shim_dir = core.paths.shim_dir(&bot.id);
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("swarmoo"));
    let _ = generate_shims(&shim_dir, &exe, &DEFAULT_SHIM_TOOLS);
    let current_path = augmented_user_path();
    let shim_env = build_shim_env(&shim_dir, &current_path);
    let project_safety = core
        .store
        .get_project(&bot.project_id)
        .ok()
        .flatten()
        .map(|p| p.safety_mode);
    let safety_mode = bot
        .safety_mode
        .or(project_safety)
        .unwrap_or_else(|| core.config.lock().default_safety_mode);
    let hot_token_budget = core.config.lock().hot_token_budget.max(1);
    let hot_context = materialize_hot_context_full(
        &core.store,
        &core.capabilities,
        Some(project_repo),
        &core.paths.profile_dir(&bot.id),
        bot,
        hot_token_budget,
    );

    let plan = build_launch_plan(&ProfileSpec {
        paths: core.paths.clone(),
        bot_id: bot.id.clone(),
        project_id: bot.project_id.clone(),
        engine: bot.engine,
        role: bot.role,
        safety_mode,
        bare_profile: bot.bare_profile,
        read_only,
        mcp_enabled: bot.mcp_enabled,
        swarmoo_exe: exe,
        real_path: shim_env.real_path,
        shim_dir: Some(shim_dir),
        account_source_dir,
        worktree_path: cwd.to_path_buf(),
        model,
        effort,
        hot_context: Some(hot_context),
    })
    .map_err(|e| ("adapter_error".into(), e.to_string()))?;

    let session_id = core.next_session_id.fetch_add(1, Ordering::Relaxed);
    let core_weak = Arc::downgrade(core);
    let bot_id_cb = bot.id.clone();
    let session = core
        .pty_backend
        .spawn(
            PtySpawnOpts {
                shell: Some(plan.program),
                args: plan.args,
                cwd: Some(plan.cwd),
                env: plan.env,
                size: PtySize {
                    cols: DEFAULT_COLS,
                    rows: DEFAULT_ROWS,
                    cell_w_px: 8,
                    cell_h_px: 16,
                },
            },
            Box::new(move |msg| {
                if let Some(c) = core_weak.upgrade() {
                    on_pty_output(&c, &bot_id_cb, session_id, msg);
                }
            }),
        )
        .map_err(|e| ("pty_error".into(), e.to_string()))?;
    Ok((session_id, Arc::from(session), plan.capabilities))
}

fn resolve_account_source_dir(
    core: &DaemonCore,
    engine: EngineKind,
    account_profile: Option<&str>,
    explicit_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    if explicit_dir.is_some() {
        return explicit_dir;
    }
    let profile = account_profile?;
    let roots = core.probe_env.quota_roots();
    let candidates = match engine {
        EngineKind::Codex => &roots.codex_homes,
        EngineKind::ClaudeCode => &roots.claude_config_dirs,
        _ => return None,
    };
    candidates
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == profile)
        })
        .cloned()
}

fn persist_bot_state_async(core: &DaemonCore, bot_id: &str, state: BotState) {
    if let Some(handle) = &core.rt_handle {
        let store = core.store.clone();
        let id = bot_id.to_string();
        handle.spawn(async move {
            let _ = store.update_bot_state(&id, state).await;
        });
    }
}

fn on_pty_output(core: &Arc<DaemonCore>, bot_id: &str, session_id: u64, msg: PtyOutputMsg) {
    match msg {
        PtyOutputMsg::Data(bytes) => {
            let (
                seq,
                new_state,
                rate_limited,
                responses,
                session_ref,
                waiting_human_tail,
                cleared_waiting_human,
            ) = {
                let mut g = core.sessions.lock();
                let Some(rt) = g.get_mut(bot_id) else {
                    return;
                };
                if rt.session_id != session_id {
                    return;
                }
                rt.terminal.feed(&bytes);
                let responses = rt.terminal.drain_responses();
                let session_ref = (!responses.is_empty()).then(|| Arc::clone(&rt.session));
                rt.seq += 1;
                let titles: Vec<String> = rt
                    .terminal
                    .drain_osc_events()
                    .into_iter()
                    .filter_map(|e| match e {
                        OscEvent::Title(t) => Some(t),
                        _ => None,
                    })
                    .collect();
                rt.detector
                    .clear_hook_if_idle_manifest(&rt.terminal, &titles);
                let matched = rt
                    .detector
                    .detect_matched_from_terminal(&rt.terminal, &titles);
                if !rt.boot_ready {
                    let ready = matches!(matched, Some(BotState::Idle | BotState::WaitingHuman))
                        || (!rt.detector.has_idle_rule()
                            && (rt.terminal.bracketed_paste_mode()
                                || !rt.terminal.format_plain_active_screen().trim().is_empty()));
                    if ready {
                        rt.boot_ready = true;
                    }
                }
                let detected = matched.unwrap_or(BotState::Idle);
                let text = String::from_utf8_lossy(&bytes);
                let limited = core
                    .rate_matcher
                    .hit(&text, swarmoo_quota::ExitStatus::Ok, 0);
                if limited && rt.pending_handoff_reason.is_none() {
                    rt.pending_handoff_reason = Some("rate limit hit".into());
                }
                // Stdout `error:` regex circuit breaker intentionally removed (clean break).
                let target_state = if limited {
                    BotState::Sleeping
                } else {
                    detected
                };
                let prev_state = rt.last_state;
                rt.account_terminal_progress(prev_state, target_state);
                let changed = if target_state != rt.last_state {
                    rt.last_state = target_state;
                    Some(target_state)
                } else {
                    None
                };
                let (waiting_human_tail, cleared_waiting_human) =
                    match rt.prompt_tracker.observe(target_state, &rt.terminal) {
                        PromptTransition::Opened { screen_tail } => (Some(screen_tail), false),
                        PromptTransition::Cleared => (None, true),
                        PromptTransition::NoChange => (None, false),
                    };
                rt.last_progress_ts = core.now_utc_ts();
                (
                    rt.seq,
                    changed,
                    limited,
                    responses,
                    session_ref,
                    waiting_human_tail,
                    cleared_waiting_human,
                )
            };
            if let Some(session) = session_ref {
                for reply in responses {
                    let _ = session.write_all(&reply);
                }
            }
            core.emit_event(IpcEvent::PtyOutput {
                bot_id: bot_id.to_string(),
                seq,
                data: bytes,
            });
            if let Some(state) = new_state {
                persist_bot_state_async(core, bot_id, state);
                core.emit_event(IpcEvent::BotStateChanged {
                    bot_id: bot_id.to_string(),
                    state,
                });
            } else if rate_limited {
                persist_bot_state_async(core, bot_id, BotState::Sleeping);
            }
            if let Some(screen_tail) = waiting_human_tail
                && let Some(handle) = &core.rt_handle
            {
                let core_c = Arc::clone(core);
                let id = bot_id.to_string();
                let now = core.now_utc_ts();
                handle.spawn(async move {
                    let Ok(Some(bot)) = core_c.store.get_bot(&id) else {
                        return;
                    };
                    let item = InboxItem {
                        id: format!("inb-{}", Uuid::new_v4().simple()),
                        scope: InboxScope::User,
                        target_bot_id: Some(id.clone()),
                        project_id: Some(bot.project_id),
                        category: InboxCategory::Approval,
                        status: InboxStatus::Pending,
                        payload_json: json!({
                            "bot_id": id,
                            "nickname": bot.nickname,
                            "engine": bot.engine,
                            "kind": "cli_prompt",
                            "screen_tail": screen_tail,
                        })
                        .to_string(),
                        pow_evidence_json: None,
                        priority: PRIORITY_HUMAN,
                        created_at: now,
                    };
                    if core_c.store.insert_inbox_item(item.clone()).await.is_ok() {
                        core_c.emit_event(IpcEvent::InboxUpdated {
                            item_id: item.id,
                            scope: "user".into(),
                        });
                    }
                });
            } else if cleared_waiting_human
                && let Some(handle) = &core.rt_handle
            {
                let core_c = Arc::clone(core);
                let id = bot_id.to_string();
                handle.spawn(async move {
                    let Ok(items) = core_c
                        .store
                        .list_user_inbox(None, Some(InboxStatus::Pending))
                    else {
                        return;
                    };
                    for item in items {
                        if item.category == InboxCategory::Approval
                            && item.target_bot_id.as_deref() == Some(id.as_str())
                            && item.payload_json.contains("\"cli_prompt\"")
                            && core_c
                                .store
                                .resolve_inbox_item(&item.id, InboxStatus::Approved)
                                .await
                                .is_ok()
                        {
                            core_c.emit_event(IpcEvent::InboxUpdated {
                                item_id: item.id,
                                scope: "user".into(),
                            });
                        }
                    }
                });
            }
        }
        PtyOutputMsg::Exited(status) => {
            let is_error = status.code != 0 || status.signal.is_some();
            let next_state = if is_error {
                BotState::Error
            } else {
                BotState::Done
            };
            let notice = format!(
                "\r\n\x1b[33m[swarmoo] Process exited (code={}, signal={:?}) — click Restart to relaunch.\x1b[0m\r\n",
                status.code, status.signal
            )
            .into_bytes();
            let transitioned = {
                let mut g = core.sessions.lock();
                if let Some(rt) = g.get_mut(bot_id)
                    && rt.session_id == session_id
                    && !matches!(rt.last_state, BotState::Error | BotState::Done)
                {
                    rt.session_id = 0;
                    rt.last_state = next_state;
                    rt.terminal.feed(&notice);
                    rt.seq += 1;
                    release_inhibition(rt, &core.anti_sleep);
                    Some(rt.seq)
                } else {
                    None
                }
            };
            if let Some(seq) = transitioned {
                core.emit_event(IpcEvent::PtyOutput {
                    bot_id: bot_id.to_string(),
                    seq,
                    data: notice,
                });
                persist_bot_state_async(core, bot_id, next_state);
                core.emit_event(IpcEvent::BotStateChanged {
                    bot_id: bot_id.to_string(),
                    state: next_state,
                });
            }
        }
    }
}

pub(crate) async fn restart_bot(
    core: &Arc<DaemonCore>,
    bot_id: &str,
) -> Result<Bot, (String, String)> {
    let mut bot = core
        .store
        .get_bot(bot_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
    let old = core.sessions.lock().remove(bot_id);
    if let Some(mut rt) = old {
        let _ = rt.session.kill();
        release_inhibition(&mut rt, &core.anti_sleep);
    }
    bot.state = BotState::Idle;
    let project = core.store.get_project(&bot.project_id).map_err(err_store)?;
    if let Some(wt) = bot.worktree_path.clone()
        && !wt.is_dir()
    {
        if let Some(proj) = project.as_ref()
            && is_git_worktree_project(&proj.primary_repo_path)
        {
            let slug = wt
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let short: String = bot
                        .id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .take(24)
                        .collect();
                    format!("wt-{short}")
                });
            let recreated = core
                .worktrees
                .create(&WorktreeCreateOptions {
                    project_id: proj.id.clone(),
                    slug,
                    primary_repo: proj.primary_repo_path.clone(),
                    branch: None,
                    base_ref: "HEAD".into(),
                })
                .map_err(|e| ("worktree_error".into(), e.to_string()))?;
            if let Ok(Some(ws_cfg)) = WorkspaceConfig::load_from_repo(&proj.primary_repo_path) {
                let _ = bootstrap_workspace(&proj.primary_repo_path, &recreated.path, &ws_cfg);
            }
            bot.worktree_path = Some(recreated.path);
        } else {
            bot.worktree_path = None;
        }
        core.store.upsert_bot(bot.clone()).await.map_err(err_store)?;
    }
    let branch = bot
        .worktree_path
        .as_deref()
        .and_then(detect_worktree_branch);
    attach_runtime_session(
        core,
        &bot,
        bot.role.is_read_only(),
        bot.worktree_path.clone(),
        branch,
        project.map(|p| p.primary_repo_path),
    )?;
    core.store
        .update_bot_state(bot_id, BotState::Idle)
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: bot_id.to_string(),
        state: BotState::Idle,
    });
    if let Some(snap) = pty_snapshot_event(core, bot_id, DEFAULT_COLS, DEFAULT_ROWS) {
        core.emit_event(snap);
    }
    Ok(bot)
}

pub(crate) async fn delete_bot(core: &DaemonCore, bot_id: &str) -> Result<(), (String, String)> {
    teardown_bot(core, bot_id, true).await?;
    let _ = core.store.delete_bot(bot_id).await.map_err(err_store)?;
    Ok(())
}

pub(crate) async fn delete_project(
    core: &DaemonCore,
    project_id: &str,
) -> Result<(), (String, String)> {
    let bots = core.store.list_bots(Some(project_id)).map_err(err_store)?;
    for bot in bots {
        let _ = teardown_bot(core, &bot.id, true).await;
    }
    let _ = core
        .store
        .delete_project(project_id)
        .await
        .map_err(err_store)?;
    Ok(())
}

pub(crate) async fn teardown_bot(
    core: &DaemonCore,
    bot_id: &str,
    remove_worktree: bool,
) -> Result<(), (String, String)> {
    let removed = core.sessions.lock().remove(bot_id);
    if let Some(mut rt) = removed {
        let _ = rt.session.kill();
        release_inhibition(&mut rt, &core.anti_sleep);
        if remove_worktree
            && let (Some(repo), Some(wt)) = (rt.primary_repo, rt.worktree_path)
        {
            let _ = core.worktrees.teardown(&repo, &wt, true);
        }
    }
    if core.store.get_bot(bot_id).map_err(err_store)?.is_some() {
        let _ = core.store.update_bot_state(bot_id, BotState::Done).await;
    }
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: bot_id.to_string(),
        state: BotState::Done,
    });
    Ok(())
}

pub(crate) async fn apply_hook_report(
    core: &DaemonCore,
    bot_id: &str,
    state_hint: BotState,
) -> Result<(), (String, String)> {
    if let Some(rt) = core.sessions.lock().get_mut(bot_id) {
        rt.detector.observe_hook(state_hint);
        rt.last_state = state_hint;
        if state_hint == BotState::Idle {
            rt.boot_ready = true;
            rt.delivery_inflight_until = None;
        }
    }
    if core.store.get_bot(bot_id).map_err(err_store)?.is_some() {
        core.store
            .update_bot_state(bot_id, state_hint)
            .await
            .map_err(err_store)?;
    }
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: bot_id.to_string(),
        state: state_hint,
    });
    Ok(())
}

pub(crate) async fn ensure_bot_awake(core: &Arc<DaemonCore>, target_id: &str) {
    let needs_restart = core
        .sessions
        .lock()
        .get(target_id)
        .is_none_or(|rt| rt.session_id == 0);
    if needs_restart {
        let _ = restart_bot(core, target_id).await;
    }
}

pub(crate) fn send_pty_input(
    core: &DaemonCore,
    bot_id: &str,
    bytes: &[u8],
) -> Result<(), (String, String)> {
    let res = {
        let g = core.sessions.lock();
        match g.get(bot_id) {
            Some(rt) if rt.session_id != 0 => rt.session.write_all(bytes),
            Some(_) => {
                return Err((
                    "session_stopped".into(),
                    "Bot session has exited — click Restart to relaunch".into(),
                ));
            }
            None => {
                return Err((
                    "session_stopped".into(),
                    "Bot session is not running — click Restart to start".into(),
                ));
            }
        }
    };
    res.map_err(|e| ("io_error".into(), e.to_string()))
}

pub(crate) fn resize_pty(
    core: &DaemonCore,
    bot_id: &str,
    cols: u16,
    rows: u16,
) -> Result<(), (String, String)> {
    let mut g = core.sessions.lock();
    let Some(rt) = g.get_mut(bot_id) else {
        return Ok(());
    };
    if rt.session_id != 0 {
        rt.session
            .resize(cols, rows)
            .map_err(|e| ("io_error".into(), e.to_string()))?;
    }
    rt.terminal.resize(cols, rows);
    Ok(())
}

pub(crate) fn read_bot_terminal(
    core: &DaemonCore,
    bot_id: &str,
    tail: usize,
) -> Result<BotTerminalView, (String, String)> {
    let bot = core.store.get_bot(bot_id).map_err(err_store)?;
    let sessions = core.sessions.lock();
    if let Some(rt) = sessions.get(bot_id) {
        let (cursor_col, cursor_row) = rt.terminal.cursor_pos();
        let (nickname, engine) = match bot {
            Some(ref b) => (b.nickname.clone(), b.engine),
            None => (bot_id.to_string(), EngineKind::ClaudeCode),
        };
        let fetch_lines = tail.saturating_add(rt.terminal.rows() as usize);
        let mut lines = rt.terminal.format_plain_tail(fetch_lines);
        while lines.last().is_some_and(|l| l.is_empty()) && lines.len() > 1 {
            lines.pop();
        }
        if lines.len() > tail {
            let start = lines.len() - tail;
            lines.drain(0..start);
        }
        return Ok(BotTerminalView {
            bot_id: bot_id.to_string(),
            nickname,
            engine,
            state: rt.last_state,
            running: rt.session_id != 0,
            cols: rt.terminal.cols(),
            rows: rt.terminal.rows(),
            cursor_col,
            cursor_row,
            is_alt_screen: rt.terminal.is_alt_screen(),
            scrollback_len: rt.terminal.scrollback_len(),
            screen: rt.terminal.format_plain_active_screen(),
            lines,
            ansi_replay: String::from_utf8_lossy(&rt.terminal.format_vt_replay()).into_owned(),
        });
    }
    drop(sessions);
    let Some(bot) = bot else {
        return Err(("not_found".into(), format!("bot not found: {bot_id}")));
    };
    let status_text = format!(
        "[swarmoo] Bot '{}' ({:?}) is stopped (state: {:?}). Restart to launch its CLI session.",
        bot.nickname, bot.engine, bot.state
    );
    let mut term = Terminal::new(DEFAULT_COLS, DEFAULT_ROWS, 64);
    term.feed(status_text.as_bytes());
    Ok(BotTerminalView {
        bot_id: bot.id,
        nickname: bot.nickname,
        engine: bot.engine,
        state: bot.state,
        running: false,
        cols: DEFAULT_COLS,
        rows: DEFAULT_ROWS,
        cursor_col: 0,
        cursor_row: 0,
        is_alt_screen: false,
        scrollback_len: 0,
        screen: status_text.clone(),
        lines: vec![status_text],
        ansi_replay: String::from_utf8_lossy(&term.format_vt_replay()).into_owned(),
    })
}

pub(crate) fn pty_snapshot_event(
    core: &DaemonCore,
    bot_id: &str,
    cols: u16,
    rows: u16,
) -> Option<IpcEvent> {
    {
        let mut g = core.sessions.lock();
        if let Some(rt) = g.get_mut(bot_id) {
            if rt.session_id != 0 {
                let _ = rt.session.resize(cols, rows);
            }
            rt.terminal.resize(cols, rows);
            return Some(IpcEvent::PtySnapshot {
                bot_id: bot_id.to_string(),
                cols,
                rows,
                vt_replay: rt.terminal.format_vt_replay(),
            });
        }
    }
    let bot = core.store.get_bot(bot_id).ok().flatten()?;
    let mut term = Terminal::new(cols.max(20), rows.max(4), 64);
    let msg = format!(
        "\x1b[33m[swarmoo] Bot '{}' ({:?}) is stopped (state: {:?}).\r\nClick Restart to launch its CLI session.\x1b[0m\r\n",
        bot.nickname, bot.engine, bot.state
    );
    term.feed(msg.as_bytes());
    Some(IpcEvent::PtySnapshot {
        bot_id: bot_id.to_string(),
        cols: cols.max(20),
        rows: rows.max(4),
        vt_replay: term.format_vt_replay(),
    })
}

pub(crate) async fn run_session_maintenance(core: &Arc<DaemonCore>, now: i64) {
    let mut breaker_due: Vec<(String, String)> = Vec::new();
    let mut handoff_due: Vec<(String, String)> = Vec::new();
    let mut rotate_due: Vec<String> = Vec::new();

    let snap = core.last_quota.lock().clone();
    let reserve = core.config.lock().reserve_percent;

    {
        let mut g = core.sessions.lock();
        for (bot_id, rt) in g.iter_mut() {
            if matches!(rt.last_state, BotState::Done | BotState::Error) {
                continue;
            }
            if rt.turns >= core.options.breaker_max_turns {
                breaker_due.push((bot_id.clone(), "max_turns_exceeded".into()));
                continue;
            }
            let is_actively_working = matches!(
                rt.last_state,
                BotState::Thinking
                    | BotState::Coding
                    | BotState::Running
                    | BotState::Reviewing
                    | BotState::Communicating
            );
            if is_actively_working && now - rt.last_progress_ts >= core.options.breaker_stall_secs {
                breaker_due.push((bot_id.clone(), "session_stalled".into()));
                continue;
            }
            if is_actively_working
                && !rt.detector.has_idle_rule()
                && now - rt.last_progress_ts >= 15
            {
                rt.last_state = BotState::Idle;
                rt.delivery_inflight_until = None;
            }
            if let Some(reason) = rt.pending_handoff_reason.take() {
                handoff_due.push((bot_id.clone(), reason));
                continue;
            }
            if !is_actively_working {
                if rt.last_state == BotState::Idle {
                    rt.account_active_screen_delta();
                }
                if evaluate_rotation(
                    rt.estimated_tokens,
                    core.options.context_budget_tokens,
                    DEFAULT_ROTATION_THRESHOLD,
                    false,
                )
                .should_rotate
                {
                    rotate_due.push(bot_id.clone());
                }
            }
        }
    }

    for (bot_id, reason) in breaker_due {
        let _ = trip_circuit_breaker(core, &bot_id, &reason, 0).await;
    }

    if !snap.windows.is_empty() {
        let active_ids: Vec<String> = core.sessions.lock().keys().cloned().collect();
        for bot_id in active_ids {
            if handoff_due.iter().any(|(id, _)| id == &bot_id) {
                continue;
            }
            if let Ok(Some(bot)) = core.store.get_bot(&bot_id)
                && bot.role == BotRole::Worker
                && !matches!(bot.state, BotState::Done | BotState::Error)
                && let Some(reason) =
                    needs_handoff(&snap, bot.engine, bot.account_profile.as_deref(), reserve)
            {
                handoff_due.push((bot_id, reason));
            }
        }
    }

    for (bot_id, reason) in handoff_due {
        let _ = perform_hot_handoff_internal(core, &bot_id, &reason).await;
    }

    for bot_id in rotate_due {
        let _ = rotate_session_context(core, &bot_id).await;
    }
}

async fn trip_circuit_breaker(
    core: &Arc<DaemonCore>,
    bot_id: &str,
    reason: &str,
    duration_ms: u64,
) -> Result<(), (String, String)> {
    let bot = core
        .store
        .get_bot(bot_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;

    let to_kill = {
        let mut g = core.sessions.lock();
        g.get_mut(bot_id).map(|rt| {
            rt.session_id = 0;
            rt.last_state = BotState::Error;
            release_inhibition(rt, &core.anti_sleep);
            Arc::clone(&rt.session)
        })
    };
    if let Some(session) = to_kill {
        let _ = session.kill();
    }
    core.store
        .update_bot_state(bot_id, BotState::Error)
        .await
        .map_err(err_store)?;
    let _ = core
        .store
        .cas_set_blackboard(
            &bot_namespace(&bot.id),
            "breaker_snapshot",
            0,
            &json!({ "reason": reason, "ts": core.now_utc_ts() }).to_string(),
            "daemon",
        )
        .await;
    core.store
        .record_cost(CostLedgerEntry {
            id: format!("cost-{}", Uuid::new_v4().simple()),
            project_id: bot.project_id.clone(),
            bot_id: bot.id.clone(),
            role: bot.role,
            engine: bot.engine,
            model_slot: bot.model_slot,
            duration_ms,
            turns: 1,
            est_usage_json: "{}".into(),
            reason: format!("breaker:{reason}"),
            created_at: core.now_utc_ts(),
        })
        .await
        .map_err(err_store)?;
    let _ = crate::collab::send_inbox(
        core,
        InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some(bot.project_id),
            sender_bot_id: None,
            category: InboxCategory::Blocker,
            payload_json: json!({ "bot_id": bot.id, "reason": reason }).to_string(),
            pow_evidence_json: None,
            priority: PRIORITY_HUMAN,
        },
    )
    .await;
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: bot_id.to_string(),
        state: BotState::Error,
    });
    Ok(())
}

async fn perform_hot_handoff_internal(
    core: &Arc<DaemonCore>,
    bot_id: &str,
    reason: &str,
) -> Result<String, (String, String)> {
    let bot = core
        .store
        .get_bot(bot_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
    let snap = core.last_quota.lock().clone();
    let reserve = core.config.lock().reserve_percent;
    let candidates =
        discover_handoff_candidates(&*core.probe_env, bot.engine, bot.account_profile.as_deref());
    let branch = core
        .sessions
        .lock()
        .get(bot_id)
        .and_then(|rt| rt.branch.clone())
        .or_else(|| bot.worktree_path.as_deref().and_then(detect_worktree_branch))
        .unwrap_or_else(|| "HEAD".into());

    let decision = select_handoff(HandoffRequest {
        current_engine: bot.engine,
        current_profile: bot.account_profile.as_deref(),
        candidates: &candidates,
        snapshot: &snap,
        reserve_percent: reserve,
        slot: bot.model_slot,
        branch: &branch,
        reason,
    })
    .map_err(|e| ("handoff_error".into(), e.to_string()))?;

    let wt_path = bot.worktree_path.clone();
    if let Some(wt) = wt_path.as_deref() {
        let _ = safe_git_command(Some(wt)).args(["add", "-A"]).output();
        let _ = safe_git_command(Some(wt))
            .args(["commit", "-m", "chore: hot-handoff checkpoint"])
            .output();
    }

    let base_handoff_md = build_handoff_md(&HandoffInput {
        task_id: Some(bot.id.clone()),
        goals: vec![format!("Continue branch {branch}")],
        verified_progress: vec![reason.to_string()],
        pow_evidence: None,
        remaining_work: vec![decision.instructions.clone()],
        key_paths: wt_path
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    });
    let api_cfg = core.config.lock().custom_llm_api.clone();
    let handoff_md =
        maybe_summarize_handoff(core.summarizer.as_ref(), api_cfg.as_ref(), base_handoff_md).await;

    teardown_bot(core, bot_id, false).await?;

    let next_bot = spawn_bot_inner(
        core,
        BotSpawnSpec {
            id: None,
            project_id: bot.project_id.clone(),
            nickname: Some(format!("{}-ho", bot.nickname)),
            avatar_id: Some(bot.avatar_id.clone()),
            engine: decision.target_engine,
            role: bot.role,
            model_slot: bot.model_slot,
            safety_mode: bot.safety_mode,
            account_profile: decision.target_profile,
            mcp_enabled: bot.mcp_enabled,
            bare_profile: bot.bare_profile,
            worktree_slug: None,
            branch: Some(branch.clone()),
        },
        wt_path,
        decision.target_config_dir,
    )
    .await?;

    let handoff_ready = core
        .sessions
        .lock()
        .get_mut(&next_bot.id)
        .map(|rt| {
            rt.branch = Some(branch);
            rt.is_boot_ready(core.options.boot_ready_timeout)
        })
        .unwrap_or(false);
    let handoff_text = format!("handoff.md\n{handoff_md}");
    if handoff_ready {
        let _ = deliver_to_session(
            &core.sessions,
            &next_bot.id,
            &handoff_text,
            core.options.submit_delay,
            false,
            Duration::ZERO,
        )
        .await;
    } else {
        let _ = core
            .store
            .enqueue_event(EventNew {
                dedup_key: format!("handoff:{}:{}", next_bot.id, core.now_utc_ts()),
                kind: "prompt".into(),
                target_bot_id: Some(next_bot.id.clone()),
                priority: PRIORITY_ADMIN,
                payload_json: json!({ "text": handoff_text }).to_string(),
                created_at: core.now_utc_ts(),
            })
            .await;
    }
    Ok(next_bot.id)
}

pub(crate) async fn sleepytoken_tick(
    core: &Arc<DaemonCore>,
    project_id: &str,
) -> Result<SleepytokenTickResult, (String, String)> {
    const ALL_ENGINES: &[EngineKind] = &[
        EngineKind::ClaudeCode,
        EngineKind::Codex,
        EngineKind::Agy,
        EngineKind::OpenCode,
        EngineKind::Pi,
        EngineKind::DshTui,
    ];
    let cfg = core.config.lock().sleepytoken.clone();
    if !cfg.enabled {
        return Ok(SleepytokenTickResult {
            ran: false,
            reason: Some("disabled".into()),
            bot_id: None,
            branch: None,
            candidate_text: None,
        });
    }
    let project = core
        .store
        .get_project(project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("project not found: {project_id}")))?;
    let sessions_dir = core.paths.logs_dir();
    let candidates = collect_candidates(
        &*core.probe_env,
        &SleepytokenContext {
            project_id,
            repo_path: &project.primary_repo_path,
            swarmoo_sessions_dir: Some(sessions_dir.as_path()),
            enabled_engines: ALL_ENGINES,
            config: &cfg,
        },
    );
    let snap = core.last_quota.lock().clone();
    let Some(decision) = evaluate_trigger(
        &cfg,
        &snap,
        core.probe_env.now_utc(),
        ALL_ENGINES,
        &candidates,
    ) else {
        return Ok(SleepytokenTickResult {
            ran: false,
            reason: Some("gate_not_met".into()),
            bot_id: None,
            branch: None,
            candidate_text: None,
        });
    };

    let slug = swarmoo_worktree::branch_to_path_slug(&decision.branch);
    let worker = spawn_bot(
        core,
        BotSpawnSpec {
            id: None,
            project_id: project.id.clone(),
            nickname: Some("Sleepytoken".into()),
            avatar_id: Some("sleepy".into()),
            engine: decision.engine,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: decision.account_profile,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: Some(slug),
            branch: Some(decision.branch.clone()),
        },
    )
    .await?;

    let _ = crate::collab::send_inbox(
        core,
        InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some(project.id),
            sender_bot_id: None,
            category: InboxCategory::Deliverable,
            payload_json: json!({
                "bot_id": worker.id,
                "branch": decision.branch,
                "idea": decision.candidate.text,
            })
            .to_string(),
            pow_evidence_json: None,
            priority: PRIORITY_WORKER,
        },
    )
    .await;

    Ok(SleepytokenTickResult {
        ran: true,
        reason: None,
        bot_id: Some(worker.id),
        branch: Some(decision.branch),
        candidate_text: Some(decision.candidate.text),
    })
}

pub(crate) async fn rotate_session_context(
    core: &Arc<DaemonCore>,
    bot_id: &str,
) -> Result<bool, (String, String)> {
    let used_tokens = core
        .sessions
        .lock()
        .get(bot_id)
        .map(|rt| rt.estimated_tokens)
        .unwrap_or(0);
    let decision = evaluate_rotation(
        used_tokens,
        core.options.context_budget_tokens,
        DEFAULT_ROTATION_THRESHOLD,
        false,
    );
    if !decision.should_rotate {
        return Ok(false);
    }
    let bot = core
        .store
        .get_bot(bot_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("bot not found: {bot_id}")))?;
    let project = core.store.get_project(&bot.project_id).ok().flatten();
    let project_repo = project.as_ref().map(|p| p.primary_repo_path.as_path());
    let hot_token_budget = core.config.lock().hot_token_budget.max(1);
    let hot = materialize_hot_context_for_bot(
        &core.store,
        &core.capabilities,
        project_repo,
        &core.paths.profile_dir(&bot.id),
        &bot,
        hot_token_budget,
    );
    let base_handoff_md = build_handoff_md(&HandoffInput {
        task_id: Some(bot.id.clone()),
        goals: vec!["Resume after context rotation".into()],
        verified_progress: vec![format!("usage_ratio={:.2}", decision.usage_ratio)],
        pow_evidence: None,
        remaining_work: vec!["Continue pending task".into()],
        key_paths: bot
            .worktree_path
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    });
    let api_cfg = core.config.lock().custom_llm_api.clone();
    let handoff_md =
        maybe_summarize_handoff(core.summarizer.as_ref(), api_cfg.as_ref(), base_handoff_md).await;

    let Some((old_session, wt, read_only)) = ({
        let mut g = core.sessions.lock();
        g.get_mut(bot_id).and_then(|rt| {
            if matches!(rt.last_state, BotState::Done | BotState::Error) {
                return None;
            }
            rt.session_id = 0;
            release_inhibition(rt, &core.anti_sleep);
            Some((
                Arc::clone(&rt.session),
                rt.worktree_path
                    .clone()
                    .or_else(|| project.as_ref().map(|p| p.primary_repo_path.clone())),
                rt.read_only,
            ))
        })
    }) else {
        return Ok(false);
    };
    let _ = old_session.kill();
    drop(old_session);

    let cwd = wt.unwrap_or_else(|| core.paths.home().to_path_buf());
    let resolved = project.as_ref().and_then(|p| {
        resolve_slot_for_engine(&core.effective_project_tiering(p), bot.model_slot, bot.engine).ok()
    });
    let model = resolved.as_ref().map(|r| r.model.clone());
    let effort = resolved.and_then(|r| r.effort);
    let account_source_dir =
        resolve_account_source_dir(core, bot.engine, bot.account_profile.as_deref(), None);
    let (fresh_session_id, fresh, capabilities) = spawn_pty_with_profile(
        core,
        &bot,
        project_repo.unwrap_or(&cwd),
        &cwd,
        read_only,
        account_source_dir,
        model,
        effort,
    )?;
    let mut fresh_opt = Some(fresh);
    let cold_boot_wait = cold_boot_wait(core);
    let rotated = {
        let mut g = core.sessions.lock();
        g.get_mut(bot_id).and_then(|rt| {
            if matches!(rt.last_state, BotState::Done | BotState::Error) {
                return None;
            }
            let fresh = fresh_opt.take().expect("fresh session");
            Some(reset_runtime_after_rotation(
                rt,
                &bot,
                fresh_session_id,
                fresh,
                capabilities,
                cold_boot_wait,
                core.now_utc_ts(),
                &core.anti_sleep,
            ))
        })
    };
    let Some((displaced_session, ev)) = rotated else {
        if let Some(unused_fresh) = fresh_opt {
            let _ = unused_fresh.kill();
            drop(unused_fresh);
        }
        return Ok(false);
    };
    drop(displaced_session);
    core.emit_event(ev);
    persist_bot_state_async(core, bot_id, BotState::Idle);
    core.emit_event(IpcEvent::BotStateChanged {
        bot_id: bot_id.to_string(),
        state: BotState::Idle,
    });
    let rotation_text = format!("{hot}\n\n{handoff_md}");
    let boot_ready = core
        .sessions
        .lock()
        .get(bot_id)
        .is_some_and(|rt| rt.is_boot_ready(core.options.boot_ready_timeout));
    if boot_ready {
        let _ = deliver_to_session(
            &core.sessions,
            bot_id,
            &rotation_text,
            core.options.submit_delay,
            false,
            Duration::ZERO,
        )
        .await;
    } else {
        let _ = core
            .store
            .enqueue_event(EventNew {
                dedup_key: format!("rotate:{bot_id}:{fresh_session_id}"),
                kind: "prompt".into(),
                target_bot_id: Some(bot_id.to_string()),
                priority: PRIORITY_ADMIN,
                payload_json: json!({ "text": rotation_text }).to_string(),
                created_at: core.now_utc_ts(),
            })
            .await;
    }
    Ok(true)
}

fn pick_unique_nickname(locale: swarmoo_core::Locale, existing: &[Bot]) -> String {
    let pool = i18n::nickname_pool(locale);
    let used: HashSet<String> = existing
        .iter()
        .map(|b| b.nickname.to_ascii_lowercase())
        .collect();
    for &name in pool {
        if !used.contains(&name.to_ascii_lowercase()) {
            return name.to_string();
        }
    }
    let base = pool[existing.len() % pool.len()];
    for n in 2..=99 {
        let candidate = format!("{base}-{n}");
        if !used.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{base}-{}", existing.len() + 1)
}

pub(crate) fn release_bot_sessions_on_shutdown(core: &DaemonCore) {
    let ids: Vec<String> = core.sessions.lock().keys().cloned().collect();
    for id in ids {
        let removed = core.sessions.lock().remove(&id);
        if let Some(mut rt) = removed {
            let _ = rt.session.kill();
            release_inhibition(&mut rt, &core.anti_sleep);
        }
    }
}
