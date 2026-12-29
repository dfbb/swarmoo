use std::sync::Arc;

use swarmoo_core::{IpcEvent, SwarmBusKind, SwarmBusMessage, redact_secrets};

use crate::core::{DaemonCore, err_store};
use crate::orchestrator::auth::CallerPrincipal;

const DEFAULT_BUS_CHANNEL: &str = "general";

#[allow(clippy::too_many_arguments)]
pub async fn post_bus_message(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    channel: Option<String>,
    kind: SwarmBusKind,
    content: String,
    mentions: Vec<String>,
    reply_to_seq: Option<u64>,
    requires_ack: Option<bool>,
) -> Result<SwarmBusMessage, (String, String)> {
    let run = core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .ok_or_else(|| {
            (
                "not_found".into(),
                format!("orchestration run not found: {run_id}"),
            )
        })?;
    let _ = run;

    let sender_id = match principal {
        CallerPrincipal::Human => "human".to_string(),
        CallerPrincipal::Worker(binding) => {
            if let Some(ref bound_run) = binding.run_id
                && bound_run != run_id
            {
                return Err((
                    "forbidden_worker_action".into(),
                    format!("worker token is bound to run '{bound_run}', not '{run_id}'"),
                ));
            }
            binding.worker_run_id.clone()
        }
    };

    let channel = channel
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BUS_CHANNEL.to_string());
    let cleaned_mentions: Vec<String> = mentions
        .into_iter()
        .map(|m| m.trim().trim_start_matches('@').to_string())
        .filter(|m| !m.is_empty())
        .collect();
    let requires_ack =
        requires_ack.unwrap_or_else(|| kind.default_requires_ack() || !cleaned_mentions.is_empty());
    let redacted = redact_secrets(&content);
    let now = core.now_utc_ts();

    let draft = SwarmBusMessage {
        run_id: run_id.to_string(),
        seq: 0,
        channel,
        sender_id: sender_id.clone(),
        kind,
        content: redacted,
        mentions: cleaned_mentions,
        reply_to_seq,
        requires_ack,
        acked_by: Vec::new(),
        created_at: now,
    };
    let saved = core
        .store
        .append_swarm_bus_message(draft)
        .await
        .map_err(|e| match e {
            swarmoo_store::StoreError::NotFound(msg) => ("not_found".into(), msg),
            other => err_store(other),
        })?;

    if matches!(principal, CallerPrincipal::Worker(_)) {
        core.orchestration.touch_worker_activity(&sender_id, now);
    }
    core.emit_event(IpcEvent::SwarmBusMessageAdded(saved.clone()));
    core.notify_scheduler();
    Ok(saved)
}

pub fn read_bus_messages(
    core: &DaemonCore,
    run_id: &str,
    channel: Option<&str>,
    since_seq: Option<u64>,
    limit: Option<usize>,
    mention_target: Option<&str>,
) -> Result<Vec<SwarmBusMessage>, (String, String)> {
    if core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .is_none()
    {
        return Err((
            "not_found".into(),
            format!("orchestration run not found: {run_id}"),
        ));
    }
    let mut msgs = core
        .store
        .list_swarm_bus_messages(run_id, channel, since_seq, limit)
        .map_err(err_store)?;
    if let Some(target_raw) = mention_target {
        let target = target_raw.trim().trim_start_matches('@');
        if !target.is_empty() {
            msgs.retain(|m| {
                m.mentions
                    .iter()
                    .any(|cand| cand.trim().trim_start_matches('@') == target)
            });
        }
    }
    Ok(msgs)
}

pub async fn ack_bus_message(
    core: &Arc<DaemonCore>,
    principal: &CallerPrincipal,
    run_id: &str,
    seq: u64,
) -> Result<SwarmBusMessage, (String, String)> {
    if core
        .store
        .get_orchestration_run(run_id)
        .map_err(err_store)?
        .is_none()
    {
        return Err((
            "not_found".into(),
            format!("orchestration run not found: {run_id}"),
        ));
    }
    let actor_id = match principal {
        CallerPrincipal::Human => "human".to_string(),
        CallerPrincipal::Worker(binding) => {
            if let Some(ref bound_run) = binding.run_id
                && bound_run != run_id
            {
                return Err((
                    "forbidden_worker_action".into(),
                    format!("worker token is bound to run '{bound_run}', not '{run_id}'"),
                ));
            }
            binding.worker_run_id.clone()
        }
    };
    let now = core.now_utc_ts();
    let _ = core
        .store
        .ack_swarm_bus_message(run_id, seq, &actor_id, now)
        .await
        .map_err(err_store)?;
    if matches!(principal, CallerPrincipal::Worker(_)) {
        core.orchestration.touch_worker_activity(&actor_id, now);
    }
    let msgs = core
        .store
        .list_swarm_bus_messages(run_id, None, None, None)
        .map_err(err_store)?;
    msgs.into_iter()
        .find(|m| m.seq == seq)
        .ok_or_else(|| ("not_found".into(), format!("swarm bus message #{seq} not found")))
}

/// Internal daemon helper for posting `StallAlert` / `Escalation` messages on the Swarm Bus.
pub(crate) async fn post_daemon_bus_message(
    core: &Arc<DaemonCore>,
    run_id: &str,
    kind: SwarmBusKind,
    content: String,
    mentions: Vec<String>,
) -> Result<SwarmBusMessage, (String, String)> {
    let now = core.now_utc_ts();
    let draft = SwarmBusMessage {
        run_id: run_id.to_string(),
        seq: 0,
        channel: DEFAULT_BUS_CHANNEL.to_string(),
        sender_id: "daemon".to_string(),
        kind,
        content: redact_secrets(&content),
        mentions,
        reply_to_seq: None,
        requires_ack: false,
        acked_by: Vec::new(),
        created_at: now,
    };
    let saved = core
        .store
        .append_swarm_bus_message(draft)
        .await
        .map_err(err_store)?;
    core.emit_event(IpcEvent::SwarmBusMessageAdded(saved.clone()));
    Ok(saved)
}
