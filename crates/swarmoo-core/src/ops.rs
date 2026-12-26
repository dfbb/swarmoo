use serde_json::{Value, json};

use crate::domain::{
    BotRole, BotSpawnSpec, EngineKind, InboxCategory, InboxNew, InboxScope, InboxStatus,
    ModelSlot, PRIORITY_ADMIN, PRIORITY_WORKER, PowEvidence, SafetyMode, TaskSpec, TaskStatus,
};
use crate::ipc::{IpcRequest, IpcResponse};

pub const DEFAULT_LIST_LIMIT: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollabContext {
    pub project_id: Option<String>,
    pub bot_id: Option<String>,
    pub allow_human_fallback: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PostFilter {
    #[default]
    None,
    Projects,
    BotsByProject(Option<String>),
    Tasks {
        project_id: Option<String>,
        status: Option<TaskStatus>,
        task_id: Option<String>,
        limit: usize,
        include_pow: bool,
    },
    Inbox {
        status: Option<InboxStatus>,
        limit: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CollabOp {
    ProjectList,
    BbGet {
        namespace: Option<String>,
        project_id: Option<String>,
        key: String,
    },
    BbCasSet {
        namespace: String,
        key: String,
        expected_version: u64,
        value_json: String,
        updated_by: Option<String>,
    },
    BbSearch {
        project_id: Option<String>,
        query: String,
        tier: Option<String>,
        limit: Option<usize>,
    },
    InboxSend {
        scope: InboxScope,
        target_bot_id: Option<String>,
        project_id: Option<String>,
        sender_id: Option<String>,
        category: InboxCategory,
        payload_json: String,
        pow_evidence_json: Option<String>,
        priority: Option<i32>,
    },
    InboxList {
        scope: String,
        project_id: Option<String>,
        bot_id: Option<String>,
        status: Option<InboxStatus>,
        limit: Option<usize>,
    },
    InboxResolve {
        item_id: String,
        approved: bool,
        note: Option<String>,
    },
    ChatPost {
        project_id: Option<String>,
        channel_id: Option<String>,
        sender_id: Option<String>,
        content: String,
    },
    ChatList {
        project_id: Option<String>,
        channel_id: Option<String>,
        limit: Option<usize>,
    },
    BotList {
        project_id: Option<String>,
    },
    BotSpawn {
        project_id: Option<String>,
        engine: EngineKind,
        role: Option<BotRole>,
        nickname: Option<String>,
        model_slot: Option<ModelSlot>,
        safety_mode: Option<SafetyMode>,
        mcp_enabled: Option<bool>,
        bare_profile: Option<bool>,
        worktree_slug: Option<String>,
        branch: Option<String>,
    },
    TaskCreate {
        id: Option<String>,
        project_id: Option<String>,
        swarm_id: Option<String>,
        title: String,
        deps: Vec<String>,
        assignee_bot_id: Option<String>,
        reviewer_bot_id: Option<String>,
        branch: Option<String>,
        status: Option<TaskStatus>,
    },
    TaskList {
        project_id: Option<String>,
        status: Option<TaskStatus>,
        task_id: Option<String>,
        limit: Option<usize>,
        include_pow: bool,
    },
    TaskSubmitPow {
        task_id: String,
        pow: PowEvidence,
    },
    TaskReview {
        task_id: String,
        approved: bool,
        findings: String,
    },
}

impl CollabOp {
    pub fn plan_ipc(self, ctx: &CollabContext) -> Result<(IpcRequest, PostFilter), String> {
        let req_project = |explicit: Option<String>| -> Result<String, String> {
            explicit
                .or_else(|| ctx.project_id.clone())
                .ok_or_else(|| "missing project_id and SWARMOO_PROJECT_ID is unset".to_string())
        };
        let req_actor = |explicit: Option<String>, field: &str| -> Result<String, String> {
            explicit
                .or_else(|| ctx.bot_id.clone())
                .or_else(|| ctx.allow_human_fallback.then(|| "human".to_string()))
                .ok_or_else(|| format!("missing {field} and SWARMOO_BOT_ID is unset"))
        };

        match self {
            Self::ProjectList => Ok((IpcRequest::GetSnapshot, PostFilter::Projects)),
            Self::BbGet {
                namespace,
                project_id,
                key,
            } => {
                let ns = match namespace.filter(|s| !s.trim().is_empty()) {
                    Some(ns) => ns,
                    None => format!("project:{}", req_project(project_id)?),
                };
                Ok((IpcRequest::BbGet { namespace: ns, key }, PostFilter::None))
            }
            Self::BbCasSet {
                namespace,
                key,
                expected_version,
                value_json,
                updated_by,
            } => Ok((
                IpcRequest::BbCasSet {
                    namespace,
                    key,
                    expected_version,
                    value_json,
                    updated_by: req_actor(updated_by, "updated_by")?,
                },
                PostFilter::None,
            )),
            Self::BbSearch {
                project_id,
                query,
                tier,
                limit,
            } => Ok((
                IpcRequest::BbSearch {
                    project_id: req_project(project_id)?,
                    query,
                    tier,
                    limit: limit.unwrap_or(10),
                },
                PostFilter::None,
            )),
            Self::InboxSend {
                scope,
                target_bot_id,
                project_id,
                sender_id,
                category,
                payload_json,
                pow_evidence_json,
                priority,
            } => Ok((
                IpcRequest::InboxSend(InboxNew {
                    scope,
                    target_bot_id,
                    project_id: project_id.or_else(|| ctx.project_id.clone()),
                    sender_bot_id: sender_id.or_else(|| ctx.bot_id.clone()),
                    category,
                    payload_json,
                    pow_evidence_json,
                    priority: priority.unwrap_or(match scope {
                        InboxScope::User => PRIORITY_ADMIN,
                        InboxScope::Bot => PRIORITY_WORKER,
                    }),
                }),
                PostFilter::None,
            )),
            Self::InboxList {
                scope,
                project_id,
                bot_id,
                status,
                limit,
            } => Ok((
                IpcRequest::InboxList {
                    scope,
                    project_id: project_id.or_else(|| ctx.project_id.clone()),
                    bot_id,
                },
                PostFilter::Inbox {
                    status,
                    limit: limit.unwrap_or(DEFAULT_LIST_LIMIT),
                },
            )),
            Self::InboxResolve {
                item_id,
                approved,
                note,
            } => Ok((
                IpcRequest::InboxResolve {
                    item_id,
                    approved,
                    note,
                },
                PostFilter::None,
            )),
            Self::ChatPost {
                project_id,
                channel_id,
                sender_id,
                content,
            } => Ok((
                IpcRequest::ChatPost {
                    project_id: req_project(project_id)?,
                    channel_id: channel_id.unwrap_or_else(|| "main".to_string()),
                    sender_id: req_actor(sender_id, "sender_id")?,
                    content,
                },
                PostFilter::None,
            )),
            Self::ChatList {
                project_id,
                channel_id,
                limit,
            } => Ok((
                IpcRequest::ChatList {
                    project_id: req_project(project_id)?,
                    channel_id: channel_id.unwrap_or_else(|| "main".to_string()),
                    limit: limit.unwrap_or(50),
                },
                PostFilter::None,
            )),
            Self::BotList { project_id } => Ok((
                IpcRequest::GetSnapshot,
                PostFilter::BotsByProject(project_id.or_else(|| ctx.project_id.clone())),
            )),
            Self::BotSpawn {
                project_id,
                engine,
                role,
                nickname,
                model_slot,
                safety_mode,
                mcp_enabled,
                bare_profile,
                worktree_slug,
                branch,
            } => {
                let role = role.unwrap_or(BotRole::Worker);
                Ok((
                    IpcRequest::BotSpawn(BotSpawnSpec {
                        id: None,
                        project_id: req_project(project_id)?,
                        nickname,
                        avatar_id: None,
                        engine,
                        role,
                        model_slot: model_slot.unwrap_or_else(|| role.default_model_slot()),
                        safety_mode,
                        account_profile: None,
                        mcp_enabled: mcp_enabled.unwrap_or(true),
                        bare_profile: bare_profile.unwrap_or_else(|| role.default_bare_profile()),
                        worktree_slug,
                        branch,
                    }),
                    PostFilter::None,
                ))
            }
            Self::TaskCreate {
                id,
                project_id,
                swarm_id,
                title,
                deps,
                assignee_bot_id,
                reviewer_bot_id,
                branch,
                status,
            } => Ok((
                IpcRequest::TaskUpsert(TaskSpec {
                    id,
                    project_id: req_project(project_id)?,
                    swarm_id,
                    title,
                    deps,
                    assignee_bot_id,
                    reviewer_bot_id,
                    branch,
                    status,
                }),
                PostFilter::None,
            )),
            Self::TaskList {
                project_id,
                status,
                task_id,
                limit,
                include_pow,
            } => Ok((
                IpcRequest::GetSnapshot,
                PostFilter::Tasks {
                    project_id: project_id.or_else(|| ctx.project_id.clone()),
                    status,
                    task_id,
                    limit: limit.unwrap_or(DEFAULT_LIST_LIMIT),
                    include_pow,
                },
            )),
            Self::TaskSubmitPow { task_id, pow } => {
                Ok((IpcRequest::TaskSubmitPow { task_id, pow }, PostFilter::None))
            }
            Self::TaskReview {
                task_id,
                approved,
                findings,
            } => Ok((
                IpcRequest::TaskReviewVerdict {
                    task_id,
                    approved,
                    findings,
                },
                PostFilter::None,
            )),
        }
    }
}

pub fn project_response(resp: IpcResponse, filter: PostFilter) -> Value {
    match (resp, filter) {
        (IpcResponse::Snapshot(snap), PostFilter::Projects) => Value::Array(
            snap.projects
                .into_iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "primary_repo_path": p.primary_repo_path,
                        "safety_mode": p.safety_mode,
                    })
                })
                .collect(),
        ),
        (IpcResponse::Snapshot(snap), PostFilter::BotsByProject(pid)) => {
            let bots: Vec<_> = snap
                .bots
                .into_iter()
                .filter(|b| matches_project_filter(&b.project_id, pid.as_deref(), &snap.projects))
                .collect();
            serde_json::to_value(bots).unwrap_or_else(|_| json!([]))
        }
        (
            IpcResponse::Snapshot(snap),
            PostFilter::Tasks {
                project_id,
                status,
                task_id,
                limit,
                include_pow,
            },
        ) => {
            let mut tasks: Vec<_> = snap
                .tasks
                .into_iter()
                .filter(|t| {
                    matches_project_filter(&t.project_id, project_id.as_deref(), &snap.projects)
                })
                .filter(|t| status.is_none_or(|s| t.status == s))
                .filter(|t| task_id.as_deref().is_none_or(|id| t.id == id))
                .collect();
            tasks.sort_by_key(|t| matches!(t.status, TaskStatus::Done));
            tasks.truncate(limit);
            if !include_pow && task_id.is_none() {
                for t in &mut tasks {
                    if t.status == TaskStatus::Done {
                        t.pow_evidence_json = None;
                    }
                }
            }
            serde_json::to_value(tasks).unwrap_or_else(|_| json!([]))
        }
        (IpcResponse::InboxItems(mut items), PostFilter::Inbox { status, limit }) => {
            if let Some(st) = status {
                items.retain(|it| it.status == st);
            }
            items.sort_by(|a, b| {
                (a.status != InboxStatus::Pending)
                    .cmp(&(b.status != InboxStatus::Pending))
                    .then_with(|| b.created_at.cmp(&a.created_at))
            });
            items.truncate(limit);
            for it in &mut items {
                if it.status != InboxStatus::Pending {
                    it.pow_evidence_json = None;
                }
            }
            serde_json::to_value(items).unwrap_or_else(|_| json!([]))
        }
        (other, _) => other.to_payload_json(),
    }
}

fn resolve_snapshot_project_id(raw: &str, projects: &[crate::domain::Project]) -> Option<String> {
    let trimmed = raw.trim();
    if projects.iter().any(|p| p.id == trimmed) {
        return Some(trimmed.to_string());
    }
    projects
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(trimmed))
        .map(|p| p.id.clone())
}

fn matches_project_filter(
    target_pid: &str,
    filter: Option<&str>,
    projects: &[crate::domain::Project],
) -> bool {
    let Some(raw) = filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if raw.eq_ignore_ascii_case("all") || raw == "*" {
        return true;
    }
    resolve_snapshot_project_id(raw, projects).is_some_and(|resolved| target_pid == resolved)
        || target_pid == raw
}
