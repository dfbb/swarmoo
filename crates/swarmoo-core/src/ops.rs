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

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}
