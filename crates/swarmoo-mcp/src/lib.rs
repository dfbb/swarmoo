#![recursion_limit = "256"]

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use swarmoo_core::{
    AuditLayer, BotRole, BotSpawnSpec, DEFAULT_LIST_LIMIT, EngineKind, InboxCategory, InboxNew,
    InboxScope, InboxStatus, IpcClient, IpcRequest, IpcResponse, ModelSlot,
    OrchestrationRunStatus, OrchestrationStrategyInput, PlanProposal, PowCommandResult,
    PowEvidence, RatchetSpec, RequestContext, ResolvedCapabilityBundle, ReviewFinding,
    ReviewSeverity, RiskLane, SafetyMode,
    SkillBindingEntry, SwarmBusKind, SwarmooPaths, TaskExecutionMode, TaskSpec, TaskStatus,
    validate_review_findings,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub const TOOL_NAMES: [&str; 25] = [
    "bb_get",
    "bb_cas_set",
    "bb_search",
    "inbox_send",
    "inbox_list",
    "inbox_ack",
    "chat_post",
    "chat_list",
    "task_submit_pow",
    "bot_list",
    "bot_spawn",
    "task_create",
    "task_list",
    "task_review",
    "project_list",
    "skill_list",
    "skill_read",
    "orchestration_list",
    "orchestration_status",
    "orchestration_propose_plan",
    "orchestration_audit_submit",
    "orchestration_handoff_get",
    "swarm_bus_post",
    "swarm_bus_read",
    "swarm_bus_ack",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpContext {
    pub socket_path: PathBuf,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    pub bundle_hash: Option<String>,
    pub run_id: Option<String>,
    pub bundles_dir: Option<PathBuf>,
    pub worker_token: Option<String>,
}

impl McpContext {
    pub fn new(socket_path: PathBuf, bot_id: Option<String>, project_id: Option<String>) -> Self {
        Self {
            socket_path,
            bot_id,
            project_id,
            bundle_hash: None,
            run_id: None,
            bundles_dir: None,
            worker_token: None,
        }
    }

    pub fn with_worker_env(
        mut self,
        bundle_hash: Option<String>,
        run_id: Option<String>,
    ) -> Self {
        self.bundle_hash = non_empty_opt(bundle_hash);
        self.run_id = non_empty_opt(run_id);
        self
    }

    pub fn with_bundles_dir(mut self, bundles_dir: Option<PathBuf>) -> Self {
        self.bundles_dir = bundles_dir;
        self
    }

    pub fn with_worker_token(mut self, worker_token: Option<String>) -> Self {
        self.worker_token = non_empty_opt(worker_token);
        self
    }

    pub fn from_paths_and_env(paths: &SwarmooPaths) -> Self {
        let run_id = non_empty_env("SWARMOO_RUN_ID");
        let bot_id = non_empty_env("SWARMOO_BOT_ID").or_else(|| run_id.clone());
        let project_id = non_empty_env("SWARMOO_PROJECT_ID");
        let bundle_hash = non_empty_env("SWARMOO_BUNDLE_HASH");
        let worker_token = non_empty_env("SWARMOO_WORKER_TOKEN");
        Self::new(paths.ipc_socket(), bot_id, project_id)
            .with_worker_env(bundle_hash, run_id)
            .with_bundles_dir(Some(paths.bundles_dir()))
            .with_worker_token(worker_token)
    }

    pub fn from_env_values(
        swarmoo_home: Option<PathBuf>,
        user_home: Option<PathBuf>,
        bot_id: Option<String>,
        project_id: Option<String>,
    ) -> std::io::Result<Self> {
        let paths = SwarmooPaths::from_env_with_home(swarmoo_home, user_home)?;
        Ok(Self::new(
            paths.ipc_socket(),
            non_empty_opt(bot_id),
            non_empty_opt(project_id),
        )
        .with_bundles_dir(Some(paths.bundles_dir())))
    }

    fn request_context(&self) -> RequestContext {
        RequestContext {
            project_id: self.project_id.clone(),
            bot_id: self.bot_id.clone().or_else(|| self.run_id.clone()),
            bundle_hash: self.bundle_hash.clone(),
            allow_human_fallback: false,
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    non_empty_opt(std::env::var(key).ok())
}

fn non_empty_opt(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

fn resolve_optional_project_filter(
    explicit: Option<String>,
    rc: &RequestContext,
) -> Option<String> {
    match explicit.as_deref() {
        Some("all") | Some("*") => None,
        Some(_) => explicit,
        None => rc.project_id.clone(),
    }
}

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "bb_get",
            "description": "Read a versioned Blackboard entry by namespace (or project_id -> 'project:<id>') and key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "namespace": { "type": "string" },
                    "project_id": { "type": "string" },
                    "key": { "type": "string" }
                },
                "required": ["key"],
                "additionalProperties": false
            }
        },
        {
            "name": "bb_cas_set",
            "description": "Atomically update a Blackboard entry using compare-and-swap expected_version.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "namespace": { "type": "string" },
                    "key": { "type": "string" },
                    "expected_version": { "type": "integer", "minimum": 0 },
                    "value_json": { "type": "string" },
                    "updated_by": { "type": "string" }
                },
                "required": ["namespace", "key", "expected_version", "value_json"],
                "additionalProperties": false
            }
        },
        {
            "name": "bb_search",
            "description": "Search Blackboard and memory entries using FTS5 snippets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "query": { "type": "string" },
                    "tier": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "inbox_send",
            "description": "Post a new item into the User or Bot Inbox. When scope='bot', target_bot_id is required.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["user", "bot"] },
                    "target_bot_id": { "type": "string" },
                    "project_id": { "type": "string" },
                    "sender_id": { "type": "string" },
                    "category": {
                        "type": "string",
                        "enum": ["decision", "approval", "blocker", "deliverable", "request", "error", "wake"]
                    },
                    "payload_json": { "type": "string" },
                    "pow_evidence_json": { "type": "string" },
                    "priority": { "type": "integer" }
                },
                "required": ["scope", "category", "payload_json"],
                "additionalProperties": false
            }
        },
        {
            "name": "inbox_list",
            "description": "List User or Bot Inbox items (pending-first, newest-first, default limit 20).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["user", "bot"] },
                    "project_id": { "type": "string" },
                    "bot_id": { "type": "string" },
                    "status": { "type": "string", "enum": ["pending", "approved", "rejected", "resolved"] },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "inbox_ack",
            "description": "Approve, reject, or resolve an Inbox item by ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "approved": { "type": "boolean" },
                    "note": { "type": "string" }
                },
                "required": ["item_id", "approved"],
                "additionalProperties": false
            }
        },
        {
            "name": "chat_post",
            "description": "Post a message to a Project Chat or Swarm channel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "channel_id": { "type": "string" },
                    "sender_id": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["content"],
                "additionalProperties": false
            }
        },
        {
            "name": "chat_list",
            "description": "List recent messages from a Project Chat or Swarm channel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "channel_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "task_submit_pow",
            "description": "Submit structured Proof-of-Work evidence for a Blackboard task (never bypasses Daemon Ratchets).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "pow": {
                        "type": "object",
                        "properties": {
                            "commands": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "command": { "type": "string" },
                                        "exit_code": { "type": "integer" },
                                        "summary": { "type": "string" }
                                    },
                                    "required": ["command", "exit_code", "summary"],
                                    "additionalProperties": false
                                }
                            },
                            "diff_stat": { "type": "string" },
                            "notes": { "type": "string" }
                        },
                        "required": ["commands", "diff_stat"],
                        "additionalProperties": false
                    }
                },
                "required": ["task_id", "pow"],
                "additionalProperties": false
            }
        },
        {
            "name": "bot_list",
            "description": "List resident Bots in the current, specified project, or across all projects ('all'/'*').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "bot_spawn",
            "description": "Spawn a new resident Bot in the current or specified project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "engine": {
                        "type": "string",
                        "enum": ["claude_code", "codex", "agy", "open_code", "pi", "dsh_tui"]
                    },
                    "role": {
                        "type": "string",
                        "enum": ["admin", "planner", "worker", "reviewer"]
                    },
                    "nickname": { "type": "string" },
                    "model_slot": {
                        "type": "string",
                        "enum": ["planner", "coder", "reviewer", "automation_summarizer"]
                    },
                    "safety_mode": {
                        "type": "string",
                        "enum": ["tiered", "yolo"]
                    },
                    "mcp_enabled": { "type": "boolean" },
                    "bare_profile": { "type": "boolean" },
                    "worktree_slug": { "type": "string" },
                    "branch": { "type": "string" }
                },
                "required": ["engine"],
                "additionalProperties": false
            }
        },
        {
            "name": "task_create",
            "description": "Create or update a Blackboard task with Risk Lane, scope lease, scenarios, and DAG dependencies.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "project_id": { "type": "string" },
                    "swarm_id": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "deps": { "type": "array", "items": { "type": "string" } },
                    "lane": { "type": "string", "enum": ["fast", "standard", "full"] },
                    "execution_mode": { "type": "string", "enum": ["single", "race"] },
                    "scope": { "type": "string" },
                    "write_allowlist": { "type": "array", "items": { "type": "string" } },
                    "scenarios": { "type": "array", "items": { "type": "string" } },
                    "prompt_override": { "type": "string" },
                    "skill_ops": { "type": "array", "items": { "type": "object" } },
                    "ratchets": { "type": "array", "items": { "type": "object" } },
                    "spec_key": { "type": "string" },
                    "race_engines": {
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": ["claude_code", "codex", "agy", "open_code", "pi", "dsh_tui"]
                        }
                    },
                    "assignee_bot_id": { "type": "string" },
                    "branch": { "type": "string" },
                    "status": {
                        "type": "string",
                        "enum": [
                            "blocked",
                            "pending",
                            "in_progress",
                            "ratcheting",
                            "ready_for_review",
                            "reviewing",
                            "rework",
                            "race_judging",
                            "done",
                            "escalated"
                        ]
                    }
                },
                "required": ["title"],
                "additionalProperties": false
            }
        },
        {
            "name": "task_list",
            "description": "List Blackboard tasks (active-first, newest-first, default limit 20; omits pow_evidence_json on done tasks unless include_pow=true or task_id is set).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "status": {
                        "type": "string",
                        "enum": [
                            "blocked",
                            "pending",
                            "in_progress",
                            "ratcheting",
                            "ready_for_review",
                            "reviewing",
                            "rework",
                            "race_judging",
                            "done",
                            "escalated"
                        ]
                    },
                    "lane": { "type": "string", "enum": ["fast", "standard", "full"] },
                    "task_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "include_pow": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "task_review",
            "description": "Submit a structured review verdict with BLOCKER (file, line >= 1, rationale) and NIT findings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "summary": { "type": "string" },
                    "winner_candidate": { "type": "string", "enum": ["a", "b"] },
                    "findings": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "severity": { "type": "string", "enum": ["blocker", "nit"] },
                                "file": { "type": "string" },
                                "line": { "type": "integer", "minimum": 1 },
                                "rationale": { "type": "string" }
                            },
                            "required": ["severity", "rationale"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["task_id", "summary"],
                "additionalProperties": false
            }
        },
        {
            "name": "project_list",
            "description": "List all Swarmoo projects for cross-project discovery and aggregation.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "skill_list",
            "description": "List active always and on_demand Skills available in the current pinned bundle or context.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "bundle_hash": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "skill_read",
            "description": "Read a Skill's SKILL.md, references/<file>, or scripts/<file> on demand (records telemetry).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "skill_id": { "type": "string" },
                    "subpath": { "type": "string" },
                    "project_id": { "type": "string" },
                    "bundle_hash": { "type": "string" }
                },
                "required": ["skill_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "orchestration_list",
            "description": "List Orchestration Runs filtered by project_id ('all'/'*' for cross-project), strategy, status, or limit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string" },
                    "strategy": {
                        "type": "string",
                        "enum": ["boost", "swarm", "teamwork", "goal"]
                    },
                    "status": {
                        "type": "string",
                        "enum": [
                            "planning",
                            "awaiting_plan_approval",
                            "running",
                            "rotating",
                            "auditing",
                            "paused",
                            "stopped_by_limit",
                            "escalated",
                            "completed",
                            "cancelled"
                        ]
                    },
                    "limit": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "orchestration_status",
            "description": "Fetch full orchestration run state including milestones, generations, latest handoff, audit verdicts, proposed ratchets, and worker runs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" }
                },
                "required": ["run_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "orchestration_propose_plan",
            "description": "Submit an initial Milestone plan or dynamic ReplanProposal for non-completed, non-in-flight milestones (Planner only; Daemon enforces immutability, security floors, and ProposedRatchet gating).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "proposal": {
                        "type": "object",
                        "properties": {
                            "milestones": { "type": "array", "items": { "type": "object" } },
                            "proposed_ratchets": { "type": "array", "items": { "type": "object" } },
                            "summary": { "type": "string" }
                        },
                        "additionalProperties": false
                    }
                },
                "required": ["run_id", "proposal"],
                "additionalProperties": false
            }
        },
        {
            "name": "orchestration_audit_submit",
            "description": "Submit a structured spec_conformance, adversarial_audit, or challenge verdict authenticated via SWARMOO_WORKER_TOKEN.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "milestone_scope": { "type": "string" },
                    "layer": {
                        "type": "string",
                        "enum": ["spec_conformance", "adversarial_audit", "challenge"]
                    },
                    "approved": { "type": "boolean" },
                    "summary": { "type": "string" },
                    "findings": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "severity": { "type": "string", "enum": ["blocker", "nit"] },
                                "file": { "type": "string" },
                                "line": { "type": "integer", "minimum": 1 },
                                "rationale": { "type": "string" }
                            },
                            "required": ["severity", "rationale"],
                            "additionalProperties": false
                        }
                    },
                    "winner_candidate": { "type": "string" }
                },
                "required": ["run_id", "milestone_scope", "layer", "approved", "summary"],
                "additionalProperties": false
            }
        },
        {
            "name": "orchestration_handoff_get",
            "description": "Read a verified Dual-Layer Generation Handoff or Failover snapshot for an orchestration run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "generation": { "type": "integer", "minimum": 1 },
                    "handoff_id": { "type": "string" }
                },
                "required": ["run_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "swarm_bus_post",
            "description": "Post a typed coordination message to the run's Swarm Bus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "channel": { "type": "string" },
                    "kind": {
                        "type": "string",
                        "enum": [
                            "assign",
                            "progress",
                            "done",
                            "challenge",
                            "handover",
                            "stall_alert",
                            "escalation"
                        ]
                    },
                    "content": { "type": "string" },
                    "mentions": { "type": "array", "items": { "type": "string" } },
                    "reply_to_seq": { "type": "integer", "minimum": 1 },
                    "requires_ack": { "type": "boolean" }
                },
                "required": ["run_id", "kind", "content"],
                "additionalProperties": false
            }
        },
        {
            "name": "swarm_bus_read",
            "description": "Read Swarm Bus messages for a run filtered by channel, since_seq, mention_target, and limit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "channel": { "type": "string" },
                    "since_seq": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1 },
                    "mention_target": { "type": "string" }
                },
                "required": ["run_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "swarm_bus_ack",
            "description": "Explicitly acknowledge a Swarm Bus message sequence number to satisfy Stall Monitor tracking.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "run_id": { "type": "string" },
                    "seq": { "type": "integer", "minimum": 1 }
                },
                "required": ["run_id", "seq"],
                "additionalProperties": false
            }
        }
    ])
}

pub async fn run_stdio_mcp(paths: SwarmooPaths) -> anyhow::Result<()> {
    let ctx = McpContext::from_paths_and_env(&paths);
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_mcp_io(stdin, stdout, ctx).await
}

pub async fn run_mcp_io<R, W>(reader: R, mut writer: W, ctx: McpContext) -> anyhow::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_rpc_line(&line, &ctx).await {
            let mut out = serde_json::to_string(&reply)?;
            out.push('\n');
            writer.write_all(out.as_bytes()).await?;
            writer.flush().await?;
        }
    }
    Ok(())
}

pub async fn handle_rpc_line(line: &str, ctx: &McpContext) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return Some(rpc_error(Value::Null, -32700, format!("parse error: {err}")));
        }
    };

    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let Some(id) = id else {
        return None;
    };
    let Some(method) = method else {
        return Some(rpc_error(id, -32600, "missing method field".into()));
    };

    match method {
        "initialize" => Some(rpc_ok(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "swarmoo-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )),
        "ping" => Some(rpc_ok(id, json!({}))),
        "tools/list" => Some(rpc_ok(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => Some(handle_tool_call(id, params, ctx).await),
        other => Some(rpc_error(id, -32601, format!("method not found: {other}"))),
    }
}

struct PlannedCall {
    req: IpcRequest,
    strip_done_task_pow: bool,
    strip_non_pending_inbox_pow: bool,
    compact_skill_list: bool,
}

async fn handle_tool_call(id: Value, params: Value, ctx: &McpContext) -> Value {
    let name = match params.get("name").and_then(Value::as_str) {
        Some(n) => n,
        None => return rpc_error(id, -32602, "missing tool name".into()),
    };
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    if TOOL_NAMES.contains(&name)
        && let Err(msg) = enforce_tool_policy(name, ctx)
    {
        return rpc_ok(id, error_tool_result("forbidden_worker_action", msg));
    }

    let planned = match plan_tool_call(name, args, ctx) {
        Ok(plan) => plan,
        Err(msg) => return rpc_error(id, -32602, msg),
    };

    let result = match IpcClient::request_with_token(
        &ctx.socket_path,
        &planned.req,
        ctx.worker_token.as_deref(),
    )
    .await
    {
        Ok(IpcResponse::CasConflict {
            current_version,
            current_value_json,
        }) => tool_result(
            json!({
                "status": "cas_conflict",
                "current_version": current_version,
                "current_value_json": current_value_json,
            })
            .to_string(),
            true,
        ),
        Ok(IpcResponse::Error { code, message }) => error_tool_result(&code, message),
        Ok(IpcResponse::ShimVerdict {
            allow,
            extra_args,
            reason,
        }) => tool_result(
            json!({
                "status": "unexpected_shim_verdict",
                "allow": allow,
                "extra_args": extra_args,
                "reason": reason,
            })
            .to_string(),
            true,
        ),
        Ok(resp) => {
            let val = format_response_payload(resp, &planned);
            let text = serde_json::to_string(&val).unwrap_or_else(|_| val.to_string());
            tool_result(text, false)
        }
        Err(err) => tool_result(
            json!({
                "status": "ipc_error",
                "message": err.to_string(),
            })
            .to_string(),
            true,
        ),
    };

    rpc_ok(id, result)
}

fn format_response_payload(resp: IpcResponse, planned: &PlannedCall) -> Value {
    match resp {
        IpcResponse::SkillsForContext(entries) if planned.compact_skill_list => Value::Array(
            entries
                .into_iter()
                .map(|s| {
                    json!({
                        "skill_id": s.id,
                        "version": s.version,
                        "layer": s.layer,
                        "mode": s.mode,
                        "description": s.description,
                    })
                })
                .collect(),
        ),
        other => {
            let mut val = other.to_payload_json();
            if planned.strip_done_task_pow
                && let Some(items) = val.as_array_mut()
            {
                for item in items {
                    if item.get("status").and_then(Value::as_str) == Some("done")
                        && let Some(obj) = item.as_object_mut()
                    {
                        obj.insert("pow_evidence_json".into(), Value::Null);
                    }
                }
            }
            if planned.strip_non_pending_inbox_pow
                && let Some(items) = val.as_array_mut()
            {
                for item in items {
                    if item.get("status").and_then(Value::as_str) != Some("pending")
                        && let Some(obj) = item.as_object_mut()
                    {
                        obj.insert("pow_evidence_json".into(), Value::Null);
                    }
                }
            }
            val
        }
    }
}

fn plan_tool_call(tool: &str, args: Value, ctx: &McpContext) -> Result<PlannedCall, String> {
    let rc = ctx.request_context();
    let plain = |req| PlannedCall {
        req,
        strip_done_task_pow: false,
        strip_non_pending_inbox_pow: false,
        compact_skill_list: false,
    };

    match tool {
        "bb_get" => {
            let a: BbGetArgs = parse_args(args)?;
            let namespace = rc.resolve_bb_namespace(a.namespace, a.project_id)?;
            Ok(plain(IpcRequest::BbGet {
                namespace,
                key: a.key,
            }))
        }
        "bb_cas_set" => {
            let a: BbCasSetArgs = parse_args(args)?;
            let updated_by = rc.resolve_actor(a.updated_by, "updated_by")?;
            Ok(plain(IpcRequest::BbCasSet {
                namespace: a.namespace,
                key: a.key,
                expected_version: a.expected_version,
                value_json: a.value_json,
                updated_by,
            }))
        }
        "bb_search" => {
            let a: BbSearchArgs = parse_args(args)?;
            let project_id = rc.resolve_project(a.project_id)?;
            Ok(plain(IpcRequest::BbSearch {
                project_id,
                query: a.query,
                tier: a.tier,
                limit: a.limit.unwrap_or(DEFAULT_LIST_LIMIT),
            }))
        }
        "inbox_send" => {
            let a: InboxSendArgs = parse_args(args)?;
            if a.scope == InboxScope::Bot
                && a.target_bot_id
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                return Err("target_bot_id is required when scope='bot'".into());
            }
            let project_id = a.project_id.or_else(|| rc.project_id.clone());
            let sender_bot_id = a.sender_id.or_else(|| rc.bot_id.clone());
            let priority = rc.resolve_inbox_priority(a.scope, a.priority);
            Ok(plain(IpcRequest::InboxSend(InboxNew {
                scope: a.scope,
                target_bot_id: a.target_bot_id,
                project_id,
                sender_bot_id,
                category: a.category,
                payload_json: a.payload_json,
                pow_evidence_json: a.pow_evidence_json,
                priority,
            })))
        }
        "inbox_list" => {
            let a: InboxListArgs = parse_args(args)?;
            let scope = a.scope.unwrap_or_else(|| "user".to_string());
            let project_id = if scope == "bot" {
                resolve_optional_project_filter(a.project_id, &rc)
            } else {
                a.project_id
            };
            Ok(PlannedCall {
                req: IpcRequest::InboxList {
                    scope,
                    project_id,
                    bot_id: a.bot_id,
                    status: a.status,
                    limit: Some(a.limit.unwrap_or(DEFAULT_LIST_LIMIT)),
                },
                strip_done_task_pow: false,
                strip_non_pending_inbox_pow: true,
                compact_skill_list: false,
            })
        }
        "inbox_ack" => {
            let a: InboxAckArgs = parse_args(args)?;
            Ok(plain(IpcRequest::InboxResolve {
                item_id: a.item_id,
                approved: a.approved,
                note: a.note,
            }))
        }
        "chat_post" => {
            let a: ChatPostArgs = parse_args(args)?;
            let project_id = rc.resolve_project(a.project_id)?;
            let sender_id = rc.resolve_actor(a.sender_id, "sender_id")?;
            Ok(plain(IpcRequest::ChatPost {
                project_id,
                channel_id: a.channel_id.unwrap_or_else(|| "main".to_string()),
                sender_id,
                content: a.content,
            }))
        }
        "chat_list" => {
            let a: ChatListArgs = parse_args(args)?;
            let project_id = rc.resolve_project(a.project_id)?;
            Ok(plain(IpcRequest::ChatList {
                project_id,
                channel_id: a.channel_id.unwrap_or_else(|| "main".to_string()),
                limit: a.limit.unwrap_or(DEFAULT_LIST_LIMIT),
            }))
        }
        "task_submit_pow" => {
            let a: TaskSubmitPowArgs = parse_args(args)?;
            Ok(plain(IpcRequest::TaskSubmitPow {
                task_id: a.task_id,
                pow: PowEvidence {
                    commands: a
                        .pow
                        .commands
                        .into_iter()
                        .map(|c| PowCommandResult {
                            command: c.command,
                            exit_code: c.exit_code,
                            summary: c.summary,
                        })
                        .collect(),
                    diff_stat: a.pow.diff_stat,
                    notes: a.pow.notes,
                    ratchets: Vec::new(),
                },
            }))
        }
        "bot_list" => {
            let a: ProjectFilterArgs = parse_args(args)?;
            Ok(plain(IpcRequest::BotList {
                project_id: resolve_optional_project_filter(a.project_id, &rc),
            }))
        }
        "bot_spawn" => {
            let a: BotSpawnArgs = parse_args(args)?;
            let project_id = rc.resolve_project(a.project_id)?;
            let role = a.role.unwrap_or(BotRole::Worker);
            Ok(plain(IpcRequest::BotSpawn(BotSpawnSpec {
                id: None,
                project_id,
                nickname: a.nickname,
                avatar_id: None,
                engine: a.engine,
                role,
                model_slot: a.model_slot.unwrap_or_else(|| role.default_model_slot()),
                safety_mode: a.safety_mode,
                account_profile: None,
                mcp_enabled: a.mcp_enabled.unwrap_or(true),
                bare_profile: a
                    .bare_profile
                    .unwrap_or_else(|| role.default_bare_profile()),
                worktree_slug: a.worktree_slug,
                branch: a.branch,
            })))
        }
        "task_create" => {
            let a: TaskCreateArgs = parse_args(args)?;
            let project_id = rc.resolve_project(a.project_id)?;
            Ok(plain(IpcRequest::TaskUpsert(TaskSpec {
                id: a.id,
                project_id,
                swarm_id: a.swarm_id,
                title: a.title,
                description: a.description.unwrap_or_default(),
                deps: a.deps.unwrap_or_default(),
                lane: a.lane.unwrap_or_default(),
                execution_mode: a.execution_mode.unwrap_or_default(),
                scope: a.scope,
                write_allowlist: a.write_allowlist.unwrap_or_default(),
                scenarios: a.scenarios.unwrap_or_default(),
                prompt_override: a.prompt_override,
                skill_ops: a.skill_ops.unwrap_or_default(),
                ratchets: a.ratchets.unwrap_or_default(),
                spec_key: a.spec_key,
                race_engines: a.race_engines.unwrap_or_default(),
                assignee_bot_id: a.assignee_bot_id,
                actor_id: Some(
                    ctx.run_id
                        .clone()
                        .or_else(|| rc.bot_id.clone())
                        .unwrap_or_else(|| "mcp-untrusted".into()),
                ),
                branch: a.branch,
                status: a.status,
            })))
        }
        "task_list" => {
            let a: TaskListArgs = parse_args(args)?;
            let include_pow = a.include_pow.unwrap_or(false) || a.task_id.is_some();
            Ok(PlannedCall {
                req: IpcRequest::TaskList {
                    project_id: resolve_optional_project_filter(a.project_id, &rc),
                    status: a.status,
                    lane: a.lane,
                    task_id: a.task_id,
                    limit: Some(a.limit.unwrap_or(DEFAULT_LIST_LIMIT)),
                },
                strip_done_task_pow: !include_pow,
                strip_non_pending_inbox_pow: false,
                compact_skill_list: false,
            })
        }
        "task_review" => {
            let a: TaskReviewArgs = parse_args(args)?;
            let findings: Vec<ReviewFinding> = a
                .findings
                .unwrap_or_default()
                .into_iter()
                .map(|f| ReviewFinding {
                    severity: f.severity,
                    file: f.file,
                    line: f.line,
                    rationale: f.rationale,
                    adjudication: None,
                    adjudication_note: None,
                })
                .collect();
            validate_review_findings(&findings)?;
            Ok(plain(IpcRequest::TaskReviewSubmit {
                task_id: a.task_id,
                reviewer_id: ctx.run_id.clone().or_else(|| ctx.bot_id.clone()),
                winner_candidate: a.winner_candidate,
                summary: a.summary,
                findings,
            }))
        }
        "project_list" => {
            let _: EmptyArgs = parse_args(args)?;
            Ok(plain(IpcRequest::ProjectList))
        }
        "skill_list" => {
            let a: SkillListArgs = parse_args(args)?;
            Ok(PlannedCall {
                req: IpcRequest::SkillListForContext {
                    project_id: a.project_id.or_else(|| ctx.project_id.clone()),
                    bot_id: ctx.bot_id.clone(),
                    run_id: ctx.run_id.clone(),
                    bundle_hash: rc.resolve_bundle_hash(a.bundle_hash),
                },
                strip_done_task_pow: false,
                strip_non_pending_inbox_pow: false,
                compact_skill_list: true,
            })
        }
        "skill_read" => {
            let a: SkillReadArgs = parse_args(args)?;
            Ok(plain(IpcRequest::SkillRead {
                skill_id: a.skill_id,
                subpath: a.subpath,
                project_id: a.project_id.or_else(|| ctx.project_id.clone()),
                caller_id: ctx.run_id.clone().or_else(|| ctx.bot_id.clone()),
                bundle_hash: rc.resolve_bundle_hash(a.bundle_hash),
            }))
        }
        "orchestration_list" => {
            let a: OrchestrationListArgs = parse_args(args)?;
            Ok(plain(IpcRequest::OrchestrationList {
                project_id: resolve_optional_project_filter(a.project_id, &rc),
                strategy: a.strategy,
                status: a.status,
                limit: Some(a.limit.unwrap_or(DEFAULT_LIST_LIMIT)),
            }))
        }
        "orchestration_status" => {
            let a: OrchestrationStatusArgs = parse_args(args)?;
            Ok(plain(IpcRequest::OrchestrationGet { run_id: a.run_id }))
        }
        "orchestration_propose_plan" => {
            let a: OrchestrationProposePlanArgs = parse_args(args)?;
            Ok(plain(IpcRequest::OrchestrationProposePlan {
                run_id: a.run_id,
                proposal: a.proposal,
            }))
        }
        "orchestration_audit_submit" => {
            let a: OrchestrationAuditSubmitArgs = parse_args(args)?;
            let findings = a
                .findings
                .unwrap_or_default()
                .into_iter()
                .map(|f| ReviewFinding {
                    severity: f.severity,
                    file: f.file,
                    line: f.line,
                    rationale: f.rationale,
                    adjudication: None,
                    adjudication_note: None,
                })
                .collect();
            Ok(plain(IpcRequest::OrchestrationAuditSubmit {
                run_id: a.run_id,
                milestone_scope: a.milestone_scope,
                layer: a.layer,
                approved: a.approved,
                summary: a.summary,
                findings,
                winner_candidate: a.winner_candidate,
            }))
        }
        "orchestration_handoff_get" => {
            let a: OrchestrationHandoffGetArgs = parse_args(args)?;
            Ok(plain(IpcRequest::OrchestrationHandoffGet {
                run_id: a.run_id,
                generation: a.generation,
                handoff_id: a.handoff_id,
            }))
        }
        "swarm_bus_post" => {
            let a: SwarmBusPostArgs = parse_args(args)?;
            Ok(plain(IpcRequest::SwarmBusPost {
                run_id: a.run_id,
                channel: a.channel,
                kind: a.kind,
                content: a.content,
                mentions: a.mentions.unwrap_or_default(),
                reply_to_seq: a.reply_to_seq,
                requires_ack: a.requires_ack,
            }))
        }
        "swarm_bus_read" => {
            let a: SwarmBusReadArgs = parse_args(args)?;
            Ok(plain(IpcRequest::SwarmBusRead {
                run_id: a.run_id,
                channel: a.channel,
                since_seq: a.since_seq,
                limit: Some(a.limit.unwrap_or(DEFAULT_LIST_LIMIT)),
                mention_target: a.mention_target,
            }))
        }
        "swarm_bus_ack" => {
            let a: SwarmBusAckArgs = parse_args(args)?;
            Ok(plain(IpcRequest::SwarmBusAck {
                run_id: a.run_id,
                seq: a.seq,
            }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|err| format!("invalid tool arguments: {err}"))
}

fn is_valid_bundle_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn enforce_tool_policy(tool: &str, ctx: &McpContext) -> Result<(), String> {
    let is_worker = ctx.worker_token.is_some() || ctx.run_id.is_some();
    let Some(bundle_hash) = ctx.bundle_hash.as_deref() else {
        return if is_worker {
            Err("missing SWARMOO_BUNDLE_HASH for worker tool policy enforcement".into())
        } else {
            Ok(())
        };
    };
    if !is_valid_bundle_hash(bundle_hash) {
        return Err(format!("invalid bundle hash: {bundle_hash}"));
    }
    let Some(bundles_dir) = ctx.bundles_dir.as_deref() else {
        return Err("missing bundles_dir for bundle policy enforcement".into());
    };
    let path = bundles_dir.join(format!("{bundle_hash}.json"));
    let raw = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read capability bundle {bundle_hash}: {err}"))?;
    let bundle: ResolvedCapabilityBundle = serde_json::from_str(&raw)
        .map_err(|err| format!("invalid capability bundle {bundle_hash}: {err}"))?;
    if bundle.bundle_hash != bundle_hash {
        return Err(format!("capability bundle hash mismatch for {bundle_hash}"));
    }
    if !bundle
        .policy
        .allowed_swarmoo_tools
        .iter()
        .any(|allowed| allowed == tool)
    {
        return Err(format!("tool '{tool}' is not allowed by bundle policy"));
    }
    Ok(())
}

fn error_tool_result(code: &str, message: impl Into<String>) -> Value {
    tool_result(
        json!({
            "status": "error",
            "code": code,
            "message": message.into(),
        })
        .to_string(),
        true,
    )
}

fn tool_result(text: String, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_error(id: Value, code: i32, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BbGetArgs {
    namespace: Option<String>,
    project_id: Option<String>,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BbCasSetArgs {
    namespace: String,
    key: String,
    expected_version: u64,
    value_json: String,
    updated_by: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BbSearchArgs {
    project_id: Option<String>,
    query: String,
    tier: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxSendArgs {
    scope: InboxScope,
    target_bot_id: Option<String>,
    project_id: Option<String>,
    sender_id: Option<String>,
    category: InboxCategory,
    payload_json: String,
    pow_evidence_json: Option<String>,
    priority: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxListArgs {
    scope: Option<String>,
    project_id: Option<String>,
    bot_id: Option<String>,
    status: Option<InboxStatus>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboxAckArgs {
    item_id: String,
    approved: bool,
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatPostArgs {
    project_id: Option<String>,
    channel_id: Option<String>,
    sender_id: Option<String>,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatListArgs {
    project_id: Option<String>,
    channel_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpPowCommandResult {
    command: String,
    exit_code: i32,
    summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpPowEvidence {
    commands: Vec<McpPowCommandResult>,
    diff_stat: String,
    notes: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskSubmitPowArgs {
    task_id: String,
    pow: McpPowEvidence,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectFilterArgs {
    project_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskListArgs {
    project_id: Option<String>,
    status: Option<TaskStatus>,
    lane: Option<RiskLane>,
    task_id: Option<String>,
    limit: Option<usize>,
    include_pow: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BotSpawnArgs {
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskCreateArgs {
    id: Option<String>,
    project_id: Option<String>,
    swarm_id: Option<String>,
    title: String,
    description: Option<String>,
    deps: Option<Vec<String>>,
    lane: Option<RiskLane>,
    execution_mode: Option<TaskExecutionMode>,
    scope: Option<String>,
    write_allowlist: Option<Vec<String>>,
    scenarios: Option<Vec<String>>,
    prompt_override: Option<String>,
    skill_ops: Option<Vec<SkillBindingEntry>>,
    ratchets: Option<Vec<RatchetSpec>>,
    spec_key: Option<String>,
    race_engines: Option<Vec<EngineKind>>,
    assignee_bot_id: Option<String>,
    branch: Option<String>,
    status: Option<TaskStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpReviewFinding {
    severity: ReviewSeverity,
    file: Option<String>,
    line: Option<u32>,
    rationale: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskReviewArgs {
    task_id: String,
    summary: String,
    winner_candidate: Option<String>,
    findings: Option<Vec<McpReviewFinding>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillListArgs {
    project_id: Option<String>,
    bundle_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillReadArgs {
    skill_id: String,
    subpath: Option<String>,
    project_id: Option<String>,
    bundle_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrchestrationListArgs {
    project_id: Option<String>,
    strategy: Option<OrchestrationStrategyInput>,
    status: Option<OrchestrationRunStatus>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrchestrationStatusArgs {
    run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrchestrationProposePlanArgs {
    run_id: String,
    proposal: PlanProposal,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrchestrationAuditSubmitArgs {
    run_id: String,
    milestone_scope: String,
    layer: AuditLayer,
    approved: bool,
    summary: String,
    findings: Option<Vec<McpReviewFinding>>,
    winner_candidate: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrchestrationHandoffGetArgs {
    run_id: String,
    generation: Option<u32>,
    handoff_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwarmBusPostArgs {
    run_id: String,
    channel: Option<String>,
    kind: SwarmBusKind,
    content: String,
    mentions: Option<Vec<String>>,
    reply_to_seq: Option<u64>,
    requires_ack: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwarmBusReadArgs {
    run_id: String,
    channel: Option<String>,
    since_seq: Option<u64>,
    limit: Option<usize>,
    mention_target: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SwarmBusAckArgs {
    run_id: String,
    seq: u64,
}
