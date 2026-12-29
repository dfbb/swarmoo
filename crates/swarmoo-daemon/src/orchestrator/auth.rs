use std::collections::HashMap;
use std::path::PathBuf;

use parking_lot::Mutex;
use subtle::ConstantTimeEq;
use swarmoo_core::{AuditLayer, InboxScope, IpcRequest, WorkerRunRole};

use crate::core::DaemonCore;

const TOKEN_BYTES: usize = 32;

/// Authoritative Daemon RAM-only binding for a spawned headless Worker's `SWARMOO_WORKER_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerTokenBinding {
    pub worker_run_id: String,
    pub role: WorkerRunRole,
    pub read_only: bool,
    pub run_id: Option<String>,
    pub milestone_scope: Option<String>,
    pub audit_attempt: Option<u32>,
    pub layer: Option<AuditLayer>,
    pub clean_profile_dir: Option<PathBuf>,
}

/// Authenticated caller identity resolved from the `IpcFrame::Request.worker_token` envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerPrincipal {
    Human,
    Worker(WorkerTokenBinding),
}

/// Strictly in-memory registry of 256-bit random hex capability tokens issued to headless Workers.
/// Tokens are never written to SQLite, JSONL logs, profiles, or handoff artifacts.
#[derive(Default)]
pub struct WorkerTokenRegistry {
    tokens: Mutex<HashMap<String, WorkerTokenBinding>>,
}

impl WorkerTokenRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mints a fresh 256-bit lowercase hex capability token bound strictly to `binding`.
    pub fn issue(&self, binding: WorkerTokenBinding) -> String {
        let mut raw = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut raw).expect("OS CSPRNG unavailable for worker capability token");
        let token = hex_encode(&raw);
        let mut guard = self.tokens.lock();
        guard.insert(token.clone(), binding);
        token
    }

    /// Resolves `worker_token` from the IPC/Debug API request envelope.
    /// `None` resolves to `CallerPrincipal::Human`; any blank, unknown, or revoked token fails
    /// closed with `untrusted_audit_origin`.
    pub fn resolve(&self, worker_token: Option<&str>) -> Result<CallerPrincipal, (String, String)> {
        let Some(candidate) = worker_token else {
            return Ok(CallerPrincipal::Human);
        };
        if candidate.trim().is_empty() || candidate.len() != TOKEN_BYTES * 2 {
            return Err((
                "untrusted_audit_origin".into(),
                "invalid or revoked worker capability token".into(),
            ));
        }
        let guard = self.tokens.lock();
        let candidate_bytes = candidate.as_bytes();
        let mut matched: Option<WorkerTokenBinding> = None;
        for (stored, binding) in guard.iter() {
            if stored.len() == candidate_bytes.len()
                && bool::from(stored.as_bytes().ct_eq(candidate_bytes))
            {
                matched = Some(binding.clone());
            }
        }
        match matched {
            Some(binding) => Ok(CallerPrincipal::Worker(binding)),
            None => Err((
                "untrusted_audit_origin".into(),
                "invalid or revoked worker capability token".into(),
            )),
        }
    }

    pub fn revoke(&self, token: &str) -> bool {
        self.tokens.lock().remove(token).is_some()
    }

    pub fn revoke_for_run(&self, worker_run_id: &str) -> usize {
        let mut guard = self.tokens.lock();
        let before = guard.len();
        guard.retain(|_, binding| binding.worker_run_id != worker_run_id);
        before - guard.len()
    }

    pub fn len(&self) -> usize {
        self.tokens.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.lock().is_empty()
    }
}

/// Enforces human-only control fences and audit provenance before dispatching any `IpcRequest`.
pub fn authorize_request(
    core: &DaemonCore,
    principal: &CallerPrincipal,
    req: &IpcRequest,
) -> Result<(), (String, String)> {
    match req {
        IpcRequest::OrchestrationAuditSubmit {
            run_id,
            milestone_scope,
            layer,
            ..
        } => {
            if *layer == AuditLayer::DeterministicRatchet {
                return Err((
                    "untrusted_audit_origin".into(),
                    "Layer 1 DeterministicRatchet verdicts are strictly Daemon-internal".into(),
                ));
            }
            let CallerPrincipal::Worker(binding) = principal else {
                return Err((
                    "untrusted_audit_origin".into(),
                    "audit verdict submissions require an assigned auditor worker token".into(),
                ));
            };
            if !binding.read_only
                || binding.run_id.as_deref() != Some(run_id.as_str())
                || binding.milestone_scope.as_deref() != Some(milestone_scope.as_str())
                || binding.layer != Some(*layer)
                || !role_matches_audit_layer(binding.role, *layer)
            {
                return Err((
                    "untrusted_audit_origin".into(),
                    "worker capability token does not match audit target or role".into(),
                ));
            }
            Ok(())
        }
        IpcRequest::OrchestrationStart(_)
        | IpcRequest::OrchestrationPause { .. }
        | IpcRequest::OrchestrationResume { .. }
        | IpcRequest::OrchestrationCancel { .. }
        | IpcRequest::OrchestrationRotate { .. }
        | IpcRequest::OrchestrationApprovePlan { .. }
        | IpcRequest::OrchestrationApproveRatchet { .. }
        | IpcRequest::OrchestrationAdjudicateFinding { .. }
        | IpcRequest::TaskAdjudicateFinding { .. } => {
            if matches!(principal, CallerPrincipal::Worker(_)) {
                return Err((
                    "forbidden_worker_action".into(),
                    "action requires a Human principal".into(),
                ));
            }
            Ok(())
        }
        IpcRequest::OrchestrationProposePlan { run_id, .. } => match principal {
            CallerPrincipal::Human => Ok(()),
            CallerPrincipal::Worker(binding)
                if binding.role == WorkerRunRole::Planner
                    && binding.run_id.as_deref() == Some(run_id.as_str()) =>
            {
                Ok(())
            }
            CallerPrincipal::Worker(_) => Err((
                "forbidden_worker_action".into(),
                "only Human or the assigned Planner worker may propose a plan".into(),
            )),
        },
        IpcRequest::InboxResolve { item_id, .. } | IpcRequest::InboxReopen { item_id } => {
            if matches!(principal, CallerPrincipal::Worker(_))
                && core
                    .store()
                    .get_inbox_item(item_id)
                    .ok()
                    .flatten()
                    .is_some_and(|item| item.scope == InboxScope::User)
            {
                return Err((
                    "forbidden_worker_action".into(),
                    "workers cannot resolve or reopen User Inbox items".into(),
                ));
            }
            Ok(())
        }
        IpcRequest::Ping
        | IpcRequest::SubscribeEvents
        | IpcRequest::GetSnapshot
        | IpcRequest::ConfigGet
        | IpcRequest::ProjectList
        | IpcRequest::BotList { .. }
        | IpcRequest::BotHookReport { .. }
        | IpcRequest::ChatPost { .. }
        | IpcRequest::ChatList { .. }
        | IpcRequest::InboxSend(_)
        | IpcRequest::InboxList { .. }
        | IpcRequest::BbGet { .. }
        | IpcRequest::BbList { .. }
        | IpcRequest::BbCasSet { .. }
        | IpcRequest::BbSearch { .. }
        | IpcRequest::TaskList { .. }
        | IpcRequest::TaskSubmitPow { .. }
        | IpcRequest::TaskReviewSubmit { .. }
        | IpcRequest::WorkerRunList { .. }
        | IpcRequest::WorkerRunGet { .. }
        | IpcRequest::ScopeLeaseList { .. }
        | IpcRequest::ShimCheck { .. }
        | IpcRequest::CapabilityList { .. }
        | IpcRequest::CapabilityGet { .. }
        | IpcRequest::CapabilityVersions { .. }
        | IpcRequest::SkillListForContext { .. }
        | IpcRequest::SkillRead { .. }
        | IpcRequest::CapabilityBindingList { .. }
        | IpcRequest::CapabilityPreview { .. }
        | IpcRequest::OrchestrationList { .. }
        | IpcRequest::OrchestrationGet { .. }
        | IpcRequest::OrchestrationHandoffGet { .. }
        | IpcRequest::SwarmBusPost { .. }
        | IpcRequest::SwarmBusRead { .. }
        | IpcRequest::SwarmBusAck { .. } => Ok(()),
        _ => {
            if matches!(principal, CallerPrincipal::Worker(_)) {
                return Err((
                    "forbidden_worker_action".into(),
                    "action requires a Human principal".into(),
                ));
            }
            Ok(())
        }
    }
}

pub fn role_matches_audit_layer(role: WorkerRunRole, layer: AuditLayer) -> bool {
    matches!(
        (role, layer),
        (WorkerRunRole::SpecAuditor, AuditLayer::SpecConformance)
            | (
                WorkerRunRole::AdversarialAuditor,
                AuditLayer::AdversarialAudit
            )
            | (WorkerRunRole::Challenger, AuditLayer::Challenge)
    )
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
