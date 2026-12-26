use swarmoo_core::BlackboardEntry;
use uuid::Uuid;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, PartialEq)]
pub enum CasResult {
    Ok(BlackboardEntry),
    Conflict {
        current_version: u64,
        current_value_json: String,
    },
}

pub fn project_namespace(project_id: &str) -> String {
    format!("project:{project_id}")
}

pub fn swarm_namespace(swarm_id: &str) -> String {
    format!("swarm:{swarm_id}")
}

pub fn bot_namespace(bot_id: &str) -> String {
    format!("bot:{bot_id}")
}

pub fn validate_namespace(namespace: &str) -> Result<()> {
    for prefix in ["project:", "swarm:", "bot:"] {
        if let Some(rest) = namespace.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return Ok(());
        }
    }
    Err(StoreError::InvalidNamespace(namespace.to_owned()))
}

pub fn issue_canonical_task_id() -> String {
    format!("task-{}", Uuid::new_v4().simple())
}

pub fn issue_canonical_swarm_id() -> String {
    format!("swarm-{}", Uuid::new_v4().simple())
}

pub fn issue_task_key(project_id: &str, task_id: &str) -> (String, String) {
    (
        project_namespace(project_id),
        format!("task/{}", task_id.trim_start_matches('/')),
    )
}

pub fn issue_swarm_key(swarm_id: &str, key: &str) -> (String, String) {
    (
        swarm_namespace(swarm_id),
        key.trim_start_matches('/').to_owned(),
    )
}
