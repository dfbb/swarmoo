use crate::domain::{
    InboxScope, PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER, ReviewFinding, ReviewSeverity,
};

pub const DEFAULT_LIST_LIMIT: usize = 20;

/// Thin caller-context helper replacing the duplicate `CollabOp` / `PostFilter` layer.
/// CLI and MCP callers resolve env defaults directly into typed `IpcRequest` frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestContext {
    pub project_id: Option<String>,
    pub bot_id: Option<String>,
    pub bundle_hash: Option<String>,
    pub allow_human_fallback: bool,
}

impl RequestContext {
    pub fn from_env(allow_human_fallback: bool) -> Self {
        Self {
            project_id: non_empty_env("SWARMOO_PROJECT_ID"),
            bot_id: non_empty_env("SWARMOO_BOT_ID"),
            bundle_hash: non_empty_env("SWARMOO_BUNDLE_HASH"),
            allow_human_fallback,
        }
    }

    pub fn resolve_project(&self, explicit: Option<String>) -> Result<String, String> {
        explicit
            .or_else(|| self.project_id.clone())
            .ok_or_else(|| "missing project_id and SWARMOO_PROJECT_ID is unset".to_string())
    }

    pub fn resolve_actor(&self, explicit: Option<String>, field: &str) -> Result<String, String> {
        explicit
            .or_else(|| self.bot_id.clone())
            .or_else(|| self.allow_human_fallback.then(|| "human".to_string()))
            .ok_or_else(|| format!("missing {field} and SWARMOO_BOT_ID is unset"))
    }

    pub fn resolve_actor_priority(&self, actor_id: &str, bot_priority: Option<i32>) -> i32 {
        if actor_id == "human" {
            PRIORITY_HUMAN
        } else {
            bot_priority.unwrap_or(PRIORITY_WORKER)
        }
    }

    pub fn resolve_inbox_priority(&self, scope: InboxScope, explicit: Option<i32>) -> i32 {
        explicit.unwrap_or(match scope {
            InboxScope::User => PRIORITY_ADMIN,
            InboxScope::Bot => PRIORITY_WORKER,
        })
    }

    pub fn resolve_bundle_hash(&self, explicit: Option<String>) -> Option<String> {
        explicit.or_else(|| self.bundle_hash.clone())
    }

    pub fn resolve_bb_namespace(
        &self,
        namespace: Option<String>,
        project_id: Option<String>,
    ) -> Result<String, String> {
        match namespace.filter(|s| !s.trim().is_empty()) {
            Some(ns) => Ok(ns),
            None => Ok(format!("project:{}", self.resolve_project(project_id)?)),
        }
    }
}

/// Validates structured review findings: every `Blocker` must carry a non-empty `file`,
/// `line >= 1`, and a non-empty `rationale`; `Nit` findings only require a non-empty `rationale`.
pub fn validate_review_findings(findings: &[ReviewFinding]) -> Result<(), String> {
    for (idx, f) in findings.iter().enumerate() {
        if f.rationale.trim().is_empty() {
            return Err(format!("finding[{idx}] rationale must not be empty"));
        }
        if f.severity == ReviewSeverity::Blocker {
            if f.file.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return Err(format!(
                    "blocker finding[{idx}] must include non-empty file path"
                ));
            }
            if f.line.is_none_or(|l| l == 0) {
                return Err(format!(
                    "blocker finding[{idx}] must include line >= 1"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuditValidationError {
    #[error("{0}")]
    InvalidBlockerFinding(String),
    #[error("non-approving verdict must include at least one BLOCKER finding")]
    InvalidRejectionWithoutBlocker,
    #[error("worker audit submissions must not set finding adjudication or adjudication_note")]
    ForbiddenFindingAdjudication,
}

impl AuditValidationError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidBlockerFinding(_) => "invalid_blocker_finding",
            Self::InvalidRejectionWithoutBlocker => "invalid_rejection_without_blocker",
            Self::ForbiddenFindingAdjudication => "forbidden_worker_action",
        }
    }
}

/// Validates an audit verdict submission: worker-supplied findings must not carry
/// `adjudication` or `adjudication_note`, every finding must satisfy `validate_review_findings`,
/// and non-approving verdicts must carry at least one `Blocker`.
pub fn validate_audit_verdict(
    approved: bool,
    findings: &[ReviewFinding],
) -> Result<(), AuditValidationError> {
    if findings
        .iter()
        .any(|f| f.adjudication.is_some() || f.adjudication_note.is_some())
    {
        return Err(AuditValidationError::ForbiddenFindingAdjudication);
    }
    validate_review_findings(findings).map_err(AuditValidationError::InvalidBlockerFinding)?;
    if !approved && !findings.iter().any(|f| f.severity == ReviewSeverity::Blocker) {
        return Err(AuditValidationError::InvalidRejectionWithoutBlocker);
    }
    Ok(())
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FindingAdjudication;

    fn blocker() -> ReviewFinding {
        ReviewFinding {
            severity: ReviewSeverity::Blocker,
            file: Some("src/lib.rs".into()),
            line: Some(12),
            rationale: "missing guard".into(),
            adjudication: None,
            adjudication_note: None,
        }
    }

    #[test]
    fn validate_audit_verdict_rejects_worker_supplied_adjudication_fields() {
        let mut self_dropped = blocker();
        self_dropped.adjudication = Some(FindingAdjudication::Drop);
        assert_eq!(
            validate_audit_verdict(false, &[self_dropped]).unwrap_err(),
            AuditValidationError::ForbiddenFindingAdjudication
        );

        let mut self_accepted = blocker();
        self_accepted.adjudication = Some(FindingAdjudication::Accept);
        assert_eq!(
            validate_audit_verdict(false, &[self_accepted])
                .unwrap_err()
                .code(),
            "forbidden_worker_action"
        );

        let mut with_note = blocker();
        with_note.adjudication_note = Some("looks fine to me".into());
        assert_eq!(
            validate_audit_verdict(true, &[with_note]).unwrap_err(),
            AuditValidationError::ForbiddenFindingAdjudication
        );
    }
}
