use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use swarmoo_capabilities::{
    CapabilityError, ProjectExportSource, ResolveBundleRequest, ScriptTrustEntry, ScriptTrustMap,
    TemplateBotExport, WorkspaceTemplate, export_project_template, import_project_template,
};
use swarmoo_core::{
    AssetLayer, Bot, BotRole, BotState, CapabilityAsset, CapabilityBinding, CapabilityKind,
    CapabilityPreviewResult, CapabilitySummary, CapabilityVersionRecord, ChatMessage, EngineKind,
    ImportedSkillReport, InboxCategory, InboxItem, InboxNew, InboxScope, InboxStatus, IpcEvent,
    IpcResponse, PRIORITY_HUMAN, PRIORITY_WORKER, Project, ResolvedSkillEntry, TaskSpec,
    VersionPin,
};
use swarmoo_memory::{compile_hot_memory_from_store, estimate_tokens};
use swarmoo_store::{EventNew, project_namespace};
use swarmoo_worktree::{CommandContext, CommandVerdict, PolicyMode, WorkspaceConfig, evaluate_command};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::bot_hub::ensure_bot_awake;
use crate::bot_session::{DeliverOutcome, deliver_to_session};
use crate::core::{DaemonCore, err_serde, err_store};

pub(crate) fn bot_effective_mcp(core: &DaemonCore, bot_id: &str) -> bool {
    core.sessions
        .lock()
        .get(bot_id)
        .is_some_and(|rt| rt.capabilities.effective_mcp)
}

pub(crate) fn resolve_project_id(core: &DaemonCore, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(Some(proj)) = core.store.get_project(trimmed) {
        return Some(proj.id);
    }
    core.store
        .list_projects()
        .ok()?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(trimmed))
        .map(|p| p.id)
}

pub(crate) fn resolve_bot_target(
    core: &DaemonCore,
    default_project_id: &str,
    raw_target: &str,
) -> Option<Bot> {
    let trimmed = raw_target.trim();
    let target = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if target.is_empty() {
        return None;
    }
    if let Ok(Some(bot)) = core.store.get_bot(target) {
        return Some(bot);
    }
    if let Some((proj_ref, bot_ref)) = target.split_once(':').or_else(|| target.split_once('/')) {
        let bot_ref = bot_ref.trim();
        if !bot_ref.is_empty()
            && let Some(pid) = resolve_project_id(core, proj_ref)
            && let Ok(bots) = core.store.list_bots(Some(&pid))
        {
            return bots
                .into_iter()
                .find(|b| b.id == bot_ref || b.nickname.eq_ignore_ascii_case(bot_ref));
        }
        return None;
    }
    if let Some(pid) = resolve_project_id(core, default_project_id)
        && let Ok(bots) = core.store.list_bots(Some(&pid))
    {
        return bots
            .into_iter()
            .find(|b| b.nickname.eq_ignore_ascii_case(target));
    }
    None
}

pub(crate) async fn post_chat(
    core: &Arc<DaemonCore>,
    project_id: &str,
    channel_id: &str,
    sender_id: &str,
    content: &str,
) -> Result<ChatMessage, (String, String)> {
    let sender_bot = if sender_id == "human" || sender_id == "daemon" {
        None
    } else {
        core.store.get_bot(sender_id).ok().flatten()
    };
    let (priority, sender_label) = if sender_id == "human" {
        (PRIORITY_HUMAN, "Human".to_string())
    } else if let Some(ref bot) = sender_bot {
        let label = if bot.project_id != project_id {
            format!("{}:{}", bot.project_id, bot.nickname)
        } else {
            bot.nickname.clone()
        };
        (bot.role.priority(), label)
    } else {
        (PRIORITY_WORKER, sender_id.to_string())
    };
    let cross_sender_proj = sender_bot
        .as_ref()
        .filter(|b| b.project_id != project_id)
        .map(|b| b.project_id.clone());

    let msg = ChatMessage {
        id: format!("msg-{}", Uuid::new_v4().simple()),
        project_id: project_id.to_string(),
        channel_id: channel_id.to_string(),
        sender_bot_id: sender_id.to_string(),
        priority,
        content: content.to_string(),
        created_at: core.now_utc_ts(),
    };
    core.store
        .append_chat_message(msg.clone())
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::ChatMessageAdded(msg.clone()));

    let bots = core.store.list_bots(Some(project_id)).map_err(err_store)?;
    let all_projects = core.store.list_projects().unwrap_or_default();
    let all_bots = core.store.list_bots(None).unwrap_or_default();

    if sender_id == "human" {
        let mut local_targets = parse_mentions(content, &bots);
        let mut remote_targets = Vec::new();
        for bot in parse_qualified_mentions(content, &all_projects, &all_bots) {
            if bot.project_id == project_id {
                if !local_targets.contains(&bot.id) {
                    local_targets.push(bot.id);
                }
            } else {
                remote_targets.push(bot);
            }
        }
        if local_targets.is_empty()
            && remote_targets.is_empty()
            && let Some(admin) = bots.iter().find(|b| b.role == BotRole::Admin)
        {
            local_targets.push(admin.id.clone());
        }
        for target_id in &local_targets {
            ensure_bot_awake(core, target_id).await;
            let reply_hint = format_reply_hint(channel_id, bot_effective_mcp(core, target_id));
            let formatted = format!(
                "[Swarmoo Chat #{channel_id} from {sender_label}]: {content}\n{reply_hint}"
            );
            core.preempted_bots.lock().insert(target_id.clone());
            core.store
                .enqueue_event(EventNew {
                    dedup_key: format!("chat:{}:{}", msg.id, target_id),
                    kind: "prompt".into(),
                    target_bot_id: Some(target_id.clone()),
                    priority: PRIORITY_HUMAN,
                    payload_json: json!({ "text": formatted, "channel_id": channel_id })
                        .to_string(),
                    created_at: msg.created_at,
                })
                .await
                .map_err(err_store)?;
        }
        for remote_bot in remote_targets {
            if local_targets.contains(&remote_bot.id) {
                continue;
            }
            ensure_bot_awake(core, &remote_bot.id).await;
            let reply_hint = format_cross_project_chat_reply_hint(
                project_id,
                channel_id,
                None,
                bot_effective_mcp(core, &remote_bot.id),
            );
            let formatted = format!(
                "[Cross-Project Chat from {project_id} #{channel_id} by {sender_label}]: {content}\n{reply_hint}"
            );
            core.preempted_bots.lock().insert(remote_bot.id.clone());
            core.store
                .enqueue_event(EventNew {
                    dedup_key: format!("chat:{}:{}", msg.id, remote_bot.id),
                    kind: "prompt".into(),
                    target_bot_id: Some(remote_bot.id),
                    priority: PRIORITY_HUMAN,
                    payload_json: json!({ "text": formatted, "channel_id": channel_id })
                        .to_string(),
                    created_at: msg.created_at,
                })
                .await
                .map_err(err_store)?;
        }
    } else if sender_id != "daemon" {
        let mut local_targets = parse_mentions(content, &bots);
        let mut remote_targets = Vec::new();
        for bot in parse_qualified_mentions(content, &all_projects, &all_bots) {
            if bot.id == sender_id {
                continue;
            }
            if bot.project_id == project_id {
                if !local_targets.contains(&bot.id) {
                    local_targets.push(bot.id);
                }
            } else {
                remote_targets.push(bot);
            }
        }
        local_targets.retain(|id| id != sender_id);
        if cross_sender_proj.is_some()
            && local_targets.is_empty()
            && remote_targets.is_empty()
            && let Some(admin) = bots
                .iter()
                .find(|b| b.role == BotRole::Admin && b.id != sender_id)
        {
            local_targets.push(admin.id.clone());
        }
        for target_id in &local_targets {
            ensure_bot_awake(core, target_id).await;
            let reply_hint = if let Some(ref src_proj) = cross_sender_proj {
                format_cross_project_chat_reply_hint(
                    src_proj,
                    channel_id,
                    Some(sender_label.as_str()),
                    bot_effective_mcp(core, target_id),
                )
            } else {
                format_reply_hint(channel_id, bot_effective_mcp(core, target_id))
            };
            let formatted = format!(
                "[Swarmoo Chat #{channel_id} from {sender_label}]: {content}\n{reply_hint}"
            );
            core.store
                .enqueue_event(EventNew {
                    dedup_key: format!("chat:{}:{}", msg.id, target_id),
                    kind: "prompt".into(),
                    target_bot_id: Some(target_id.clone()),
                    priority,
                    payload_json: json!({ "text": formatted, "channel_id": channel_id })
                        .to_string(),
                    created_at: msg.created_at,
                })
                .await
                .map_err(err_store)?;
        }
        for remote_bot in remote_targets {
            if local_targets.contains(&remote_bot.id) {
                continue;
            }
            ensure_bot_awake(core, &remote_bot.id).await;
            let reply_target = if sender_label.contains(':') {
                sender_label.clone()
            } else {
                format!("{project_id}:{sender_label}")
            };
            let reply_hint = format_cross_project_chat_reply_hint(
                project_id,
                channel_id,
                Some(reply_target.as_str()),
                bot_effective_mcp(core, &remote_bot.id),
            );
            let formatted = format!(
                "[Cross-Project Chat from {project_id} #{channel_id} by {sender_label}]: {content}\n{reply_hint}"
            );
            core.store
                .enqueue_event(EventNew {
                    dedup_key: format!("chat:{}:{}", msg.id, remote_bot.id),
                    kind: "prompt".into(),
                    target_bot_id: Some(remote_bot.id),
                    priority,
                    payload_json: json!({ "text": formatted, "channel_id": channel_id })
                        .to_string(),
                    created_at: msg.created_at,
                })
                .await
                .map_err(err_store)?;
        }
    }
    core.notify_scheduler();
    Ok(msg)
}

pub(crate) async fn send_inbox(
    core: &Arc<DaemonCore>,
    mut new_item: InboxNew,
) -> Result<InboxItem, (String, String)> {
    let sender_bot_id = new_item.sender_bot_id.clone();
    let mut target_bot_info: Option<Bot> = None;
    if new_item.scope == InboxScope::Bot {
        let raw_target = new_item
            .target_bot_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                (
                    "invalid_input".into(),
                    "scope=bot requires target_bot_id".into(),
                )
            })?;
        let bot = resolve_bot_target(
            core,
            new_item.project_id.as_deref().unwrap_or(""),
            raw_target,
        )
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("target bot not found: {raw_target}"),
            )
        })?;
        new_item.target_bot_id = Some(bot.id.clone());
        new_item.project_id = Some(bot.project_id.clone());
        target_bot_info = Some(bot);
    }
    let target_role = target_bot_info.as_ref().map(|b| b.role);
    let item = InboxItem {
        id: format!("inb-{}", Uuid::new_v4().simple()),
        scope: new_item.scope,
        target_bot_id: new_item.target_bot_id,
        project_id: new_item.project_id,
        category: new_item.category,
        status: InboxStatus::Pending,
        payload_json: new_item.payload_json,
        pow_evidence_json: new_item.pow_evidence_json,
        priority: new_item.priority,
        created_at: core.now_utc_ts(),
    };
    core.store
        .insert_inbox_item(item.clone())
        .await
        .map_err(err_store)?;
    if item.scope == InboxScope::Bot
        && let Some(target_id) = item.target_bot_id.clone()
    {
        ensure_bot_awake(core, &target_id).await;
        let sender_bot = sender_bot_id
            .as_deref()
            .and_then(|s| core.store.get_bot(s).ok().flatten());
        let cross_sender = sender_bot
            .as_ref()
            .zip(target_bot_info.as_ref())
            .filter(|(sb, tb)| sb.project_id != tb.project_id)
            .map(|(sb, _)| sb);
        let header = if let Some(sb) = cross_sender {
            format!(
                "[Cross-Project Inbox {:?} id={} from {}:{} ({})]",
                item.category, item.id, sb.project_id, sb.nickname, sb.id
            )
        } else if let Some(sb) = sender_bot.as_ref() {
            format!("[Inbox {:?} id={} from {}]", item.category, item.id, sb.nickname)
        } else {
            format!("[Inbox {:?} id={}]", item.category, item.id)
        };
        let mut wake_text = match item.pow_evidence_json.as_deref() {
            Some(pow) if !pow.trim().is_empty() => {
                format!("{header} {} | PoW: {}", item.payload_json, pow)
            }
            _ => format!("{header} {}", item.payload_json),
        };
        if let Some(sb) = cross_sender {
            let reply_addr = format!("{}:{}", sb.project_id, sb.nickname);
            let reply_hint = if bot_effective_mcp(core, &target_id) {
                format!(
                    "\n(To reply cross-project: call MCP inbox_send with scope=\"bot\", target_bot_id=\"{reply_addr}\", or MCP chat_post with project_id=\"{}\".)",
                    sb.project_id
                )
            } else {
                format!(
                    "\n(To reply cross-project: run `swarmoo inbox send --scope bot --target-bot \"{reply_addr}\" --category request --payload '<json>'` or `swarmoo chat post --project \"{}\" --content \"<reply>\"`.)",
                    sb.project_id
                )
            };
            wake_text.push_str(&reply_hint);
        }
        if item.category == InboxCategory::Request && target_role == Some(BotRole::Worker) {
            let hint = if bot_effective_mcp(core, &target_id) {
                "\n(Headless Worker: terminal stdout is invisible to peers — verify scripts work from any CWD, then if a task_id applies MUST call MCP task_submit_pow (or reply via MCP inbox_send / chat_post) before ending your turn.)"
            } else {
                "\n(Headless Worker: terminal stdout is invisible to peers — verify scripts work from any CWD, then if a task_id applies MUST run `swarmoo task pow --task \"<task_id>\" --command \"<verify_cmd>\" --exit-code 0 --summary \"<out>\" --diff-stat \"<files>\"` (or reply via `swarmoo inbox send` / `swarmoo msg`) before ending your turn.)"
            };
            wake_text.push_str(hint);
        }
        core.store
            .enqueue_event(EventNew {
                dedup_key: format!("inbox:{}:{target_id}", item.id),
                kind: "inbox_wake".into(),
                target_bot_id: Some(target_id),
                priority: item.priority,
                payload_json: json!({ "text": wake_text, "inbox_id": item.id }).to_string(),
                created_at: item.created_at,
            })
            .await
            .map_err(err_store)?;
        core.notify_scheduler();
    }
    core.emit_event(IpcEvent::InboxUpdated {
        item_id: item.id.clone(),
        scope: format!("{:?}", item.scope).to_lowercase(),
    });
    Ok(item)
}

pub(crate) async fn resolve_inbox(
    core: &Arc<DaemonCore>,
    item_id: &str,
    approved: bool,
    note: Option<String>,
) -> Result<InboxItem, (String, String)> {
    let existing = core.store.get_inbox_item(item_id).ok().flatten();
    if let Some(ref it) = existing
        && let Some(resolved) =
            crate::orchestrator::try_resolve_orchestration_inbox(core, it, approved, note.as_deref())
                .await?
    {
        core.emit_event(IpcEvent::InboxUpdated {
            item_id: resolved.id.clone(),
            scope: format!("{:?}", resolved.scope).to_lowercase(),
        });
        core.notify_scheduler();
        return Ok(resolved);
    }
    let was_pending = matches!(existing, Some(ref it) if it.status == InboxStatus::Pending);
    let status = if approved {
        InboxStatus::Approved
    } else {
        InboxStatus::Rejected
    };
    let resolved = core
        .store
        .resolve_inbox_item_with_note(item_id, status, note)
        .await
        .map_err(err_store)?;
    let had_shim_waiter = if let Some(tx) = core.pending_approvals.lock().remove(item_id) {
        let _ = tx.send(approved);
        true
    } else {
        false
    };
    if !had_shim_waiter && was_pending && resolved.category == InboxCategory::Approval
        && let Ok(payload) = serde_json::from_str::<Value>(&resolved.payload_json)
        && payload.get("kind").and_then(Value::as_str) == Some("cli_prompt")
        && let Some(bot_id) = payload
            .get("bot_id")
            .and_then(Value::as_str)
            .or(resolved.target_bot_id.as_deref())
    {
        let keystrokes = {
            let mut g = core.sessions.lock();
            g.get_mut(bot_id)
                .filter(|rt| rt.session_id != 0 && rt.last_state == BotState::WaitingHuman)
                .map(|rt| {
                    let stored = payload
                        .get("screen_tail")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    rt.prompt_tracker
                        .begin_resolve(&rt.terminal, stored, approved)
                })
        };
        if let Some(bytes) = keystrokes {
            let _ = crate::bot_hub::send_pty_input(core, bot_id, &bytes);
        }
    }
    if was_pending {
        crate::scheduler::on_inbox_resolved(core, &resolved, approved).await;
    }
    core.emit_event(IpcEvent::InboxUpdated {
        item_id: resolved.id.clone(),
        scope: format!("{:?}", resolved.scope).to_lowercase(),
    });
    core.notify_scheduler();
    Ok(resolved)
}

pub(crate) async fn reopen_inbox(
    core: &Arc<DaemonCore>,
    item_id: &str,
) -> Result<InboxItem, (String, String)> {
    let item = core
        .store
        .get_inbox_item(item_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("inbox item not found: {item_id}")))?;
    if item.category == InboxCategory::Approval {
        return Err((
            "conflict".into(),
            "cannot reopen irreversible approval item".into(),
        ));
    }
    let is_race_confirm = serde_json::from_str::<Value>(&item.payload_json)
        .ok()
        .and_then(|v| {
            v.get("kind")
                .and_then(Value::as_str)
                .map(|s| s == "single_engine_race_confirm")
        })
        .unwrap_or(false);
    if is_race_confirm {
        return Err((
            "conflict".into(),
            "cannot reopen single_engine_race_confirm decision".into(),
        ));
    }
    let reopened = core
        .store
        .resolve_inbox_item_with_note(item_id, InboxStatus::Pending, None)
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::InboxUpdated {
        item_id: reopened.id.clone(),
        scope: format!("{:?}", reopened.scope).to_lowercase(),
    });
    core.notify_scheduler();
    Ok(reopened)
}

pub(crate) async fn dispatch_next_event(
    core: &DaemonCore,
    now: i64,
) -> Result<Option<String>, (String, String)> {
    let candidates = core
        .store
        .peek_dispatchable_events(now, 32)
        .map_err(err_store)?;
    if candidates.is_empty() {
        return Ok(None);
    }

    for ev in &candidates {
        let Some(target) = ev.target_bot_id.clone() else {
            if core.store.claim_event(&ev.id).await.map_err(err_store)? {
                core.store.complete_event(&ev.id).await.map_err(err_store)?;
                return Ok(Some(ev.dedup_key.clone()));
            }
            continue;
        };

        let preempted = core.preempted_bots.lock().contains(&target);
        if preempted && ev.priority < PRIORITY_HUMAN {
            continue;
        }

        let ready = core
            .sessions
            .lock()
            .get(&target)
            .is_some_and(|rt| rt.is_ready_for_delivery(core.options.boot_ready_timeout));
        if !ready {
            continue;
        }

        if !core.store.claim_event(&ev.id).await.map_err(err_store)? {
            continue;
        }

        let payload: Value =
            serde_json::from_str(&ev.payload_json).unwrap_or_else(|_| json!({}));
        let first_text = payload
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or(&ev.payload_json);
        let mut claimed_ids = vec![ev.id.clone()];
        let mut combined = vec![first_text.to_string()];
        let mut total_chars = first_text.chars().count();
        for extra in candidates.iter().filter(|e| {
            e.id != ev.id
                && e.target_bot_id.as_deref() == Some(target.as_str())
                && e.priority == ev.priority
        }) {
            if claimed_ids.len() >= 4 {
                break;
            }
            let ep: Value =
                serde_json::from_str(&extra.payload_json).unwrap_or_else(|_| json!({}));
            let et = ep
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or(&extra.payload_json);
            let elen = et.chars().count();
            if total_chars + elen > 3000 {
                break;
            }
            if !core.store.claim_event(&extra.id).await.map_err(err_store)? {
                continue;
            }
            claimed_ids.push(extra.id.clone());
            combined.push(et.to_string());
            total_chars += elen;
        }
        let raw_text = combined.join("\n\n");
        let needs_prefix = core
            .sessions
            .lock()
            .get(&target)
            .is_some_and(|rt| rt.needs_context_prefix);
        let delivered_text = if needs_prefix {
            let hot_path = core.paths.profile_dir(&target).join("hot_context.md");
            let bot = core.store.get_bot(&target).ok().flatten();
            let role_label = bot
                .as_ref()
                .map(|b| format!("{:?}", b.role))
                .unwrap_or_else(|| "Worker".into());
            let tools_hint = if bot_effective_mcp(core, &target) {
                "MCP chat_post/bb_*/inbox_*/task_*/bot_*/skill_* or swarmoo CLI"
            } else {
                "swarmoo msg/chat/bb/inbox/task/bot/skill"
            };
            format!(
                "[Swarmoo {role_label} | Context: {} | Tools: {tools_hint}]\n(Headless session rule: read Context file first for role constraints; terminal stdout is invisible to peers — always report deliverables/PoW/replies via {tools_hint} before ending your turn.)\n{raw_text}",
                hot_path.display()
            )
        } else {
            raw_text
        };

        let grace = if core.pty_backend.requires_boot_readiness() {
            core.options.post_delivery_grace
        } else {
            Duration::ZERO
        };
        match deliver_to_session(
            &core.sessions,
            &target,
            &delivered_text,
            core.options.submit_delay,
            true,
            grace,
        )
        .await
        {
            DeliverOutcome::DeferredWaitingHuman
            | DeliverOutcome::DeferredBusy
            | DeliverOutcome::NoSession => {
                for cid in claimed_ids {
                    let _ = core.store.requeue_event(&cid).await;
                }
                continue;
            }
            DeliverOutcome::Delivered => {
                if needs_prefix
                    && let Some(rt) = core.sessions.lock().get_mut(&target)
                {
                    rt.needs_context_prefix = false;
                }
                if ev.priority >= PRIORITY_HUMAN {
                    core.preempted_bots.lock().remove(&target);
                }
                for cid in claimed_ids {
                    core.store.complete_event(&cid).await.map_err(err_store)?;
                }
                return Ok(Some(ev.dedup_key.clone()));
            }
        }
    }
    Ok(None)
}

pub(crate) async fn check_shim(
    core: &Arc<DaemonCore>,
    bot_id: &str,
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<IpcResponse, (String, String)> {
    let (project, wt_root, mode) = if let Ok(Some(bot)) = core.store.get_bot(bot_id) {
        let project = core
            .store
            .get_project(&bot.project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
        let read_only = core
            .sessions
            .lock()
            .get(bot_id)
            .map(|rt| rt.read_only)
            .unwrap_or(bot.role.is_read_only());
        let mode = if read_only {
            PolicyMode::ReadOnly
        } else {
            PolicyMode::from(bot.safety_mode.unwrap_or(project.safety_mode))
        };
        let wt_root = bot
            .worktree_path
            .clone()
            .unwrap_or_else(|| project.primary_repo_path.clone());
        (project, wt_root, mode)
    } else if let Ok(Some(run)) = core.store.get_worker_run(bot_id) {
        let project = core
            .store
            .get_project(&run.project_id)
            .map_err(err_store)?
            .ok_or_else(|| ("not_found".into(), "project not found".into()))?;
        let mode = if run.read_only {
            PolicyMode::ReadOnly
        } else {
            PolicyMode::from(project.safety_mode)
        };
        (project, run.worktree_path, mode)
    } else {
        return Err(("not_found".into(), format!("bot/run not found: {bot_id}")));
    };

    let ws_cfg = WorkspaceConfig::load_from_repo(&project.primary_repo_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let verdict = evaluate_command(
        &CommandContext {
            mode,
            worktree_root: &wt_root,
            cwd,
            primary_branch: Some("main"),
            write_allowlist: &ws_cfg.write_allowlist,
        },
        program,
        args,
    );
    match verdict {
        CommandVerdict::Allow { extra_args, reason } => Ok(IpcResponse::ShimVerdict {
            allow: true,
            extra_args,
            reason,
        }),
        CommandVerdict::Deny { reason } => Ok(IpcResponse::ShimVerdict {
            allow: false,
            extra_args: vec![],
            reason: Some(reason),
        }),
        CommandVerdict::ApprovalRequired { reason } => {
            let (tx, rx) = oneshot::channel();
            let item = send_inbox(
                core,
                InboxNew {
                    scope: InboxScope::User,
                    target_bot_id: Some(bot_id.to_string()),
                    project_id: Some(project.id),
                    sender_bot_id: None,
                    category: InboxCategory::Approval,
                    payload_json: json!({
                        "bot_id": bot_id,
                        "program": program,
                        "args": args,
                        "reason": reason,
                    })
                    .to_string(),
                    pow_evidence_json: None,
                    priority: PRIORITY_HUMAN,
                },
            )
            .await?;
            core.pending_approvals.lock().insert(item.id, tx);
            let approved = rx.await.unwrap_or(false);
            let extra_args = if approved && program == "git" {
                swarmoo_worktree::SAFE_GIT_ARGS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                vec![]
            };
            Ok(IpcResponse::ShimVerdict {
                allow: approved,
                extra_args,
                reason: Some(reason),
            })
        }
    }
}

// --- Capability Library & Templates ---

fn err_cap(e: CapabilityError) -> (String, String) {
    let code = match &e {
        CapabilityError::NotFound { .. } => "not_found",
        CapabilityError::InvalidSkillDir(_) => "invalid_skill_dir",
        CapabilityError::PathTraversal(_) | CapabilityError::SymlinkEscape(_) => "path_traversal",
        CapabilityError::InvalidId(_)
        | CapabilityError::InvalidLayer(_)
        | CapabilityError::InvalidFrontmatter(_)
        | CapabilityError::InvalidScenario(_) => "invalid_input",
        _ => "capability_error",
    };
    (code.into(), e.to_string())
}

fn project_repo(core: &DaemonCore, project_id: Option<&str>) -> Option<PathBuf> {
    let pid = project_id.filter(|s| !s.trim().is_empty())?;
    core.store
        .get_project(pid)
        .ok()
        .flatten()
        .map(|p| p.primary_repo_path)
}

fn load_cap_trust_map(core: &DaemonCore) -> ScriptTrustMap {
    let mut map = ScriptTrustMap::new();
    if let Ok(records) = core.store.list_skill_script_trust() {
        for rec in records {
            map.insert(
                (rec.skill_id, rec.layer),
                ScriptTrustEntry {
                    scripts_tree_sha256: rec.scripts_tree_sha256,
                    trusted: rec.trusted,
                },
            );
        }
    }
    map
}

pub(crate) fn capability_list(
    core: &DaemonCore,
    kind: Option<CapabilityKind>,
    project_id: Option<&str>,
    query: Option<&str>,
) -> Result<Vec<CapabilitySummary>, (String, String)> {
    let repo = project_repo(core, project_id);
    let mut items = core
        .capabilities
        .list_assets(kind, None, repo.as_deref(), query)
        .map_err(err_cap)?;
    let telemetry = core
        .store
        .list_skill_telemetry(None, None)
        .unwrap_or_default();
    let trust_map = load_cap_trust_map(core);

    for item in &mut items {
        if item.kind == CapabilityKind::Skill {
            if let Some(tel) = telemetry.iter().find(|t| t.skill_id == item.id) {
                item.hit_count = tel.hit_count;
                item.last_used_at = tel.last_used_at;
            }
            if let Ok(trust) =
                core.capabilities
                    .resolve_skill_trust(&item.id, item.layer, repo.as_deref(), &trust_map)
            {
                item.script_trust = Some(trust);
            }
        }
    }
    Ok(items)
}

pub(crate) fn capability_get(
    core: &DaemonCore,
    kind: CapabilityKind,
    id: &str,
    project_id: Option<&str>,
    version: VersionPin,
) -> Result<CapabilityAsset, (String, String)> {
    let repo = project_repo(core, project_id);
    core.capabilities
        .get_asset(kind, id, repo.as_deref(), version)
        .map_err(err_cap)
}

pub(crate) fn capability_save(
    core: &DaemonCore,
    kind: CapabilityKind,
    id: &str,
    layer: AssetLayer,
    project_id: Option<&str>,
    content: &str,
    note: Option<&str>,
) -> Result<CapabilityAsset, (String, String)> {
    let repo = project_repo(core, project_id);
    core.capabilities
        .save_asset(kind, id, layer, repo.as_deref(), content, note)
        .map_err(err_cap)
}

pub(crate) fn capability_delete_override(
    core: &DaemonCore,
    kind: CapabilityKind,
    id: &str,
    layer: AssetLayer,
    project_id: Option<&str>,
) -> Result<bool, (String, String)> {
    let repo = project_repo(core, project_id);
    core.capabilities
        .delete_override(kind, id, layer, repo.as_deref())
        .map_err(err_cap)
}

pub(crate) fn capability_versions(
    core: &DaemonCore,
    kind: CapabilityKind,
    id: &str,
    layer: AssetLayer,
    project_id: Option<&str>,
) -> Result<Vec<CapabilityVersionRecord>, (String, String)> {
    let repo = project_repo(core, project_id);
    core.capabilities
        .list_versions(kind, id, layer, repo.as_deref())
        .map_err(err_cap)
}

pub(crate) fn capability_rollback(
    core: &DaemonCore,
    kind: CapabilityKind,
    id: &str,
    layer: AssetLayer,
    project_id: Option<&str>,
    target_version: u32,
) -> Result<CapabilityAsset, (String, String)> {
    let repo = project_repo(core, project_id);
    core.capabilities
        .rollback_asset(kind, id, layer, repo.as_deref(), target_version)
        .map_err(err_cap)
}

pub(crate) async fn skill_import_dir(
    core: &DaemonCore,
    src_dir: &Path,
    layer: AssetLayer,
    project_id: Option<&str>,
) -> Result<ImportedSkillReport, (String, String)> {
    let repo = project_repo(core, project_id);
    let report = core
        .capabilities
        .import_skill_dir(src_dir, layer, repo.as_deref())
        .map_err(err_cap)?;
    let now = core.now_utc_ts();
    for (skill_id, sha) in &report.batch_script_hashes {
        core.store
            .set_skill_script_trust(skill_id, layer, sha, false, "import", now)
            .await
            .map_err(err_store)?;
    }
    Ok(report)
}

pub(crate) async fn skill_set_script_trust(
    core: &DaemonCore,
    skill_id: &str,
    layer: AssetLayer,
    project_id: Option<&str>,
    trusted: bool,
) -> Result<(), (String, String)> {
    let repo = project_repo(core, project_id);
    let sha = core
        .capabilities
        .skill_scripts_sha256(skill_id, layer, repo.as_deref(), &VersionPin::Latest)
        .map_err(err_cap)?
        .unwrap_or_default();
    core.store
        .set_skill_script_trust(skill_id, layer, &sha, trusted, "human", core.now_utc_ts())
        .await
        .map_err(err_store)
}

pub(crate) fn skill_list_for_context(
    core: &DaemonCore,
    project_id: Option<&str>,
    bot_id: Option<&str>,
    run_id: Option<&str>,
    bundle_hash: Option<&str>,
) -> Result<Vec<ResolvedSkillEntry>, (String, String)> {
    if let Some(hash) = bundle_hash.filter(|s| !s.trim().is_empty()) {
        let bundle = core.capabilities.load_bundle(hash).map_err(err_cap)?;
        let mut out = bundle.always_skills;
        out.extend(bundle.on_demand_skills);
        return Ok(out);
    }
    if let Some(rid) = run_id.filter(|s| !s.trim().is_empty())
        && let Ok(Some(run)) = core.store.get_worker_run(rid)
        && let Ok(bundle) = core.capabilities.load_bundle(&run.bundle_hash)
    {
        let mut out = bundle.always_skills;
        out.extend(bundle.on_demand_skills);
        return Ok(out);
    }
    let resolved_pid = project_id
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            bot_id
                .and_then(|bid| core.store.get_bot(bid).ok().flatten())
                .map(|b| b.project_id)
        });
    if let Some(pid) = resolved_pid {
        let repo = project_repo(core, Some(&pid));
        let bindings = core
            .store
            .list_capability_bindings(Some(&pid))
            .unwrap_or_default();
        let role = bot_id
            .and_then(|bid| core.store.get_bot(bid).ok().flatten())
            .map(|b| b.role)
            .unwrap_or(BotRole::Worker);
        let bundle = core
            .capabilities
            .resolve_bundle(&ResolveBundleRequest {
                project_id: &pid,
                project_repo: repo.as_deref(),
                bindings: &bindings,
                role,
                worker_role: None,
                bot_id,
                task: None,
                explicit_model_slot: None,
            })
            .map_err(err_cap)?;
        let mut out = bundle.always_skills;
        out.extend(bundle.on_demand_skills);
        return Ok(out);
    }
    let summaries = core
        .capabilities
        .list_assets(Some(CapabilityKind::Skill), None, None, None)
        .map_err(err_cap)?;
    Ok(summaries
        .into_iter()
        .map(|s| ResolvedSkillEntry {
            id: s.id,
            layer: s.layer,
            version: s.version,
            mode: s
                .default_mode
                .unwrap_or(swarmoo_core::SkillActivationMode::OnDemand),
            description: s.description,
            stripped_body: String::new(),
            root_dir: None,
        })
        .collect())
}

pub(crate) async fn skill_read(
    core: &DaemonCore,
    skill_id: &str,
    subpath: Option<&str>,
    project_id: Option<&str>,
    caller_id: Option<String>,
    bundle_hash: Option<&str>,
) -> Result<IpcResponse, (String, String)> {
    let repo = project_repo(core, project_id);
    let file = core
        .capabilities
        .read_skill_file(skill_id, subpath, repo.as_deref(), bundle_hash)
        .map_err(err_cap)?;
    let _ = core
        .store
        .record_skill_hit(&file.skill_id, caller_id, core.now_utc_ts())
        .await;
    Ok(IpcResponse::SkillFile {
        skill_id: file.skill_id,
        subpath: file.subpath,
        content: file.content,
    })
}

pub(crate) async fn capability_binding_upsert(
    core: &DaemonCore,
    binding: CapabilityBinding,
) -> Result<CapabilityBinding, (String, String)> {
    core.store
        .upsert_capability_binding(binding)
        .await
        .map_err(err_store)
}

pub(crate) fn capability_preview(
    core: &DaemonCore,
    project_id: &str,
    role: BotRole,
    bot_id: Option<&str>,
    task_spec: Option<Box<TaskSpec>>,
) -> Result<CapabilityPreviewResult, (String, String)> {
    let project = core
        .store
        .get_project(project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("project not found: {project_id}")))?;
    let bindings = core
        .store
        .list_capability_bindings(Some(project_id))
        .map_err(err_store)?;
    let tmp_task = task_spec.map(|spec| swarmoo_core::BlackboardTask {
        id: spec.id.unwrap_or_else(|| "preview".into()),
        project_id: project_id.to_string(),
        swarm_id: spec.swarm_id,
        title: spec.title,
        description: spec.description,
        deps: spec.deps,
        lane: spec.lane,
        execution_mode: spec.execution_mode,
        scope: spec.scope.unwrap_or_else(|| "repo-root".into()),
        write_allowlist: spec.write_allowlist,
        scenarios: spec.scenarios,
        prompt_override: spec.prompt_override,
        skill_ops: spec.skill_ops,
        ratchets: spec.ratchets,
        spec_key: spec.spec_key,
        race_engines: spec.race_engines,
        active_run_ids: Vec::new(),
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: spec.assignee_bot_id,
        branch: spec.branch,
        status: spec.status.unwrap_or(swarmoo_core::TaskStatus::Pending),
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: Vec::new(),
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: Vec::new(),
    });
    let bundle = core
        .capabilities
        .resolve_bundle(&ResolveBundleRequest {
            project_id,
            project_repo: Some(&project.primary_repo_path),
            bindings: &bindings,
            role,
            worker_role: None,
            bot_id,
            task: tmp_task.as_ref(),
            explicit_model_slot: None,
        })
        .map_err(err_cap)?;
    let budget_tokens = core.config.lock().hot_token_budget.max(1);
    let hot_context_md = compile_hot_memory_from_store(
        &core.store,
        project_id,
        &bundle,
        tmp_task
            .as_ref()
            .map(|t| vec![format!("Task {}: {}", t.id, t.title)])
            .unwrap_or_default(),
        budget_tokens,
    )
    .unwrap_or_else(|_| bundle.prompt_body.clone());
    let estimated_tokens = estimate_tokens(&hot_context_md);
    Ok(CapabilityPreviewResult {
        bundle,
        hot_context_md,
        estimated_tokens,
        budget_tokens,
    })
}

pub(crate) fn template_export(
    core: &DaemonCore,
    project_id: &str,
    dest: &Path,
) -> Result<PathBuf, (String, String)> {
    let project = core
        .store
        .get_project(project_id)
        .map_err(err_store)?
        .ok_or_else(|| ("not_found".into(), format!("project not found: {project_id}")))?;
    let bots = core
        .store
        .list_bots(Some(project_id))
        .map_err(err_store)?
        .into_iter()
        .map(|b| TemplateBotExport {
            role: b.role,
            engine: b.engine,
            model_slot: b.model_slot,
            safety_mode: b.safety_mode,
            account_profile: b.account_profile,
            mcp_enabled: b.mcp_enabled,
            bare_profile: b.bare_profile,
            nickname: Some(b.nickname),
            avatar_id: Some(b.avatar_id),
        })
        .collect();
    let mut custom_prompts = std::collections::BTreeMap::new();
    if let Ok(list) = core.capabilities.list_assets(
        Some(CapabilityKind::Prompt),
        Some(AssetLayer::Project),
        Some(&project.primary_repo_path),
        None,
    ) {
        for summary in list {
            if let Ok(CapabilityAsset::Prompt(p)) = core.capabilities.get_asset(
                CapabilityKind::Prompt,
                &summary.id,
                Some(&project.primary_repo_path),
                VersionPin::Latest,
            ) {
                custom_prompts.insert(p.id, p.raw_markdown);
            }
        }
    }
    let blackboard_keys = core
        .store
        .list_blackboard(&project_namespace(project_id), None)
        .map_err(err_store)?
        .into_iter()
        .map(|entry| {
            let val = serde_json::from_str::<Value>(&entry.value_json)
                .unwrap_or_else(|_| Value::String(entry.value_json));
            (entry.key, val)
        })
        .collect();
    let workspace = WorkspaceConfig::load_from_repo(&project.primary_repo_path)
        .ok()
        .flatten()
        .map(|ws| WorkspaceTemplate {
            env_files: ws.env_files,
            readonly_mounts: ws.readonly_mounts,
            cache_links: ws.cache_links,
            write_allowlist: ws.write_allowlist,
        })
        .unwrap_or_default();
    let source = ProjectExportSource {
        name: project.name.clone(),
        safety_mode: project.safety_mode,
        jrpg_theme: project.jrpg_theme,
        model_tiering: core.effective_project_tiering(&project),
        bots,
        custom_prompts,
        blackboard_keys,
        workspace,
        extra_files: Default::default(),
    };
    export_project_template(&source, dest)
        .map_err(|e| ("template_error".into(), e.to_string()))
}

pub(crate) async fn template_import(
    core: &Arc<DaemonCore>,
    src: &Path,
    repo_path: &Path,
) -> Result<Project, (String, String)> {
    let imported = import_project_template(src, repo_path)
        .map_err(|e| ("template_error".into(), e.to_string()))?;
    let mut spec = imported.project;
    let mut cfg_json = spec.config_json.unwrap_or_else(|| json!({}));
    if let Some(obj) = cfg_json.as_object_mut() {
        obj.insert(
            "model_tiering".into(),
            serde_json::to_value(&imported.template.model_tiering).map_err(err_serde)?,
        );
        obj.insert(
            "template_bots".into(),
            serde_json::to_value(&imported.bots).map_err(err_serde)?,
        );
    }
    spec.config_json = Some(cfg_json);
    spec.spawn_admin = false;
    let project = crate::bot_hub::upsert_project(core, spec).await?;
    for (id, content) in imported.custom_prompts {
        core.capabilities
            .save_asset(
                CapabilityKind::Prompt,
                &id,
                AssetLayer::Project,
                Some(repo_path),
                &content,
                Some("template_import"),
            )
            .map_err(err_cap)?;
    }
    let ns = project_namespace(&project.id);
    for (key, value) in imported.blackboard_keys {
        let _ = core
            .store
            .cas_set_blackboard(&ns, &key, 0, &value.to_string(), "template")
            .await;
    }
    let ws_path = repo_path.join(swarmoo_worktree::WORKSPACE_YAML_FILE);
    let ws_cfg = WorkspaceConfig {
        env_files: imported.workspace.env_files,
        readonly_mounts: imported.workspace.readonly_mounts,
        cache_links: imported.workspace.cache_links,
        write_allowlist: imported.workspace.write_allowlist,
    };
    if !ws_cfg.is_empty() && !ws_path.exists() {
        let _ = ws_cfg.save_to_repo(repo_path);
    }
    Ok(project)
}

// --- Mentions & Reply Hints ---

fn engine_mention_aliases(engine: EngineKind) -> &'static [&'static str] {
    match engine {
        EngineKind::ClaudeCode => &["claude", "claudecode", "claude_code"],
        EngineKind::Codex => &["codex"],
        EngineKind::Agy => &["agy", "antigravity"],
        EngineKind::OpenCode => &["opencode"],
        EngineKind::Pi => &["pi"],
        EngineKind::DshTui => &["dsh", "dsh-tui"],
    }
}

fn format_reply_hint(channel_id: &str, effective_mcp: bool) -> String {
    if effective_mcp {
        if channel_id == "main" {
            "(To reply in Project Chat, call MCP chat_post or run: swarmoo msg \"<your reply>\")".to_string()
        } else {
            format!(
                "(To reply in #{channel_id}, call MCP chat_post with channel_id=\"{channel_id}\" or run: swarmoo chat post --channel \"{channel_id}\" --content \"<your reply>\")"
            )
        }
    } else if channel_id == "main" {
        "(To reply in Project Chat, run: swarmoo msg \"<your reply>\")".to_string()
    } else {
        format!(
            "(To reply in #{channel_id}, run: swarmoo chat post --channel \"{channel_id}\" --content \"<your reply>\")"
        )
    }
}

fn format_cross_project_chat_reply_hint(
    target_project_id: &str,
    channel_id: &str,
    reply_bot_addr: Option<&str>,
    mcp_enabled: bool,
) -> String {
    let mention_prefix = reply_bot_addr
        .and_then(|addr| addr.split_once(':').map(|(_, nick)| nick).or(Some(addr)))
        .map(|nick| format!("@{nick} "))
        .unwrap_or_default();
    if mcp_enabled {
        if let Some(addr) = reply_bot_addr {
            format!(
                "(To reply cross-project: call MCP chat_post with project_id=\"{target_project_id}\", channel_id=\"{channel_id}\", content=\"{mention_prefix}<reply>\", or MCP inbox_send with scope=\"bot\", target_bot_id=\"{addr}\".)"
            )
        } else {
            format!(
                "(To reply cross-project: call MCP chat_post with project_id=\"{target_project_id}\", channel_id=\"{channel_id}\".)"
            )
        }
    } else if let Some(addr) = reply_bot_addr {
        format!(
            "(To reply cross-project: run `swarmoo chat post --project \"{target_project_id}\" --channel \"{channel_id}\" --content \"{mention_prefix}<reply>\"` or `swarmoo inbox send --scope bot --target-bot \"{addr}\" --category request --payload '<json>'`.)"
        )
    } else {
        format!(
            "(To reply cross-project: run `swarmoo chat post --project \"{target_project_id}\" --channel \"{channel_id}\" --content \"<reply>\"`.)"
        )
    }
}

fn mention_boundary_allows_prefix(content: &str, at_idx: usize) -> bool {
    let prev = content[..at_idx].chars().next_back();
    !prev.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn mention_matches_at(after_at: &str, pat: &str) -> bool {
    after_at.is_char_boundary(pat.len())
        && after_at[..pat.len()].eq_ignore_ascii_case(pat)
        && after_at[pat.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
}

fn parse_qualified_mentions(
    content: &str,
    projects: &[Project],
    all_bots: &[Bot],
) -> Vec<Bot> {
    if projects.is_empty() || all_bots.is_empty() || !content.contains('@') {
        return Vec::new();
    }
    let mut candidates: Vec<(String, &Bot)> = Vec::new();
    for proj in projects {
        let mut proj_refs = vec![proj.id.as_str()];
        if !proj.name.is_empty()
            && !proj.name.contains(char::is_whitespace)
            && !proj.name.eq_ignore_ascii_case(&proj.id)
        {
            proj_refs.push(proj.name.as_str());
        }
        for bot in all_bots.iter().filter(|b| b.project_id == proj.id) {
            let mut bot_refs = vec![bot.id.as_str()];
            if !bot.nickname.is_empty() && !bot.nickname.eq_ignore_ascii_case(&bot.id) {
                bot_refs.push(bot.nickname.as_str());
            }
            for pref in &proj_refs {
                for bref in &bot_refs {
                    for sep in [':', '/'] {
                        candidates.push((format!("{pref}{sep}{bref}"), bot));
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut out: Vec<Bot> = Vec::new();
    for (at_idx, _) in content.match_indices('@') {
        if !mention_boundary_allows_prefix(content, at_idx) {
            continue;
        }
        let after_at = &content[at_idx + 1..];
        let Some((_, bot)) = candidates
            .iter()
            .find(|(pat, _)| mention_matches_at(after_at, pat))
        else {
            continue;
        };
        if !out.iter().any(|existing| existing.id == bot.id) {
            out.push((*bot).clone());
        }
    }
    out
}

fn parse_mentions(content: &str, bots: &[Bot]) -> Vec<String> {
    if bots.is_empty() || !content.contains('@') {
        return Vec::new();
    }
    let all_ids: Vec<&str> = bots.iter().map(|b| b.id.as_str()).collect();
    let mut candidates: Vec<(String, Vec<&str>, u8)> = Vec::with_capacity(bots.len() * 3 + 3);
    for pat in ["everyone", "所有人", "all"] {
        candidates.push((pat.to_string(), all_ids.clone(), 0));
    }
    for bot in bots {
        candidates.push((bot.id.clone(), vec![bot.id.as_str()], 1));
        if !bot.nickname.is_empty() {
            candidates.push((bot.nickname.clone(), vec![bot.id.as_str()], 1));
        }
    }
    let mut alias_groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for bot in bots {
        for alias in engine_mention_aliases(bot.engine) {
            if let Some((_, ids)) = alias_groups
                .iter_mut()
                .find(|(a, _)| a.eq_ignore_ascii_case(alias))
            {
                if !ids.contains(&bot.id.as_str()) {
                    ids.push(bot.id.as_str());
                }
            } else {
                alias_groups.push((alias, vec![bot.id.as_str()]));
            }
        }
    }
    for (alias, ids) in alias_groups {
        candidates.push((alias.to_string(), ids, 2));
    }
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.2.cmp(&b.2)));

    let mut out = Vec::new();
    for (at_idx, _) in content.match_indices('@') {
        if !mention_boundary_allows_prefix(content, at_idx) {
            continue;
        }
        let after_at = &content[at_idx + 1..];
        let Some((_, targets, _)) = candidates
            .iter()
            .find(|(pat, _, _)| mention_matches_at(after_at, pat))
        else {
            continue;
        };
        for id in targets {
            if !out.iter().any(|existing| existing == id) {
                out.push((*id).to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use swarmoo_core::{BotRole, BotState, ModelSlot};

    fn mk_bot(id: &str, nickname: &str, engine: EngineKind) -> Bot {
        Bot {
            id: id.into(),
            project_id: "proj-1".into(),
            nickname: nickname.into(),
            avatar_id: "worker".into(),
            engine,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            state: BotState::Idle,
            worktree_path: None,
            bare_profile: true,
        }
    }

    #[test]
    fn parse_mentions_handles_cjk_punctuation_longest_match_and_email_boundaries() {
        let bots = vec![
            mk_bot("p3-worker", "Cody", EngineKind::Codex),
            mk_bot("p3-worker-2", "CodyTwo", EngineKind::ClaudeCode),
        ];
        assert_eq!(parse_mentions("@Cody、@p3-worker", &bots), vec!["p3-worker"]);
        assert_eq!(parse_mentions("ping @CodyTwo!", &bots), vec!["p3-worker-2"]);
        assert!(parse_mentions("email me@codex.example", &bots).is_empty());
        assert_eq!(parse_mentions("@everyone", &bots).len(), 2);
    }
}
