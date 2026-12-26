use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use swarmoo_core::{
    BotRole, CollabContext, CollabOp, EngineKind, InboxCategory, InboxScope, InboxStatus,
    IpcClient, IpcResponse, ModelSlot, PowCommandResult, PowEvidence, SafetyMode, SwarmooPaths,
    TaskStatus, project_response,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub const TOOL_NAMES: [&str; 15] = [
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
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpContext {
    pub socket_path: PathBuf,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
}

impl McpContext {
    pub fn new(socket_path: PathBuf, bot_id: Option<String>, project_id: Option<String>) -> Self {
        Self {
            socket_path,
            bot_id,
            project_id,
        }
    }

    pub fn from_paths_and_env(paths: &SwarmooPaths) -> Self {
        let bot_id = non_empty_env("SWARMOO_BOT_ID");
        let project_id = non_empty_env("SWARMOO_PROJECT_ID");
        Self::new(paths.ipc_socket(), bot_id, project_id)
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
        ))
    }

    fn collab_context(&self) -> CollabContext {
        CollabContext {
            project_id: self.project_id.clone(),
            bot_id: self.bot_id.clone(),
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
            "description": "Post a new item into the User or Bot Inbox. When scope='bot', target_bot_id is required (exact bot ID, local nickname, or cross-project '<project_id_or_name>:<nickname>').",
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
            "description": "List User or Bot Inbox items (pending-first, newest-first, default limit 20). When scope='bot', supports project-wide listing or filtering by bot_id/nickname.",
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
            "description": "Submit structured Proof-of-Work evidence for a Blackboard task.",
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
            "description": "List bots in the current, specified project (id or name), or across all projects ('all'/'*').",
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
            "description": "Spawn a new bot in the current or specified project.",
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
                    "model_slot": { "type": "string" },
                    "safety_mode": { "type": "string" },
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
            "description": "Create or update a Blackboard task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "project_id": { "type": "string" },
                    "swarm_id": { "type": "string" },
                    "title": { "type": "string" },
                    "deps": { "type": "array", "items": { "type": "string" } },
                    "assignee_bot_id": { "type": "string" },
                    "reviewer_bot_id": { "type": "string" },
                    "branch": { "type": "string" },
                    "status": {
                        "type": "string",
                        "enum": ["pending", "in_progress", "ready_for_review", "rework", "done", "blocked", "escalated"]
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
                        "enum": ["pending", "in_progress", "ready_for_review", "rework", "done", "blocked", "escalated"]
                    },
                    "task_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "include_pow": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "task_review",
            "description": "Submit a review verdict for a Blackboard task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task_id": { "type": "string" },
                    "approved": { "type": "boolean" },
                    "findings": { "type": "string" }
                },
                "required": ["task_id", "approved", "findings"],
                "additionalProperties": false
            }
        },
        {
            "name": "project_list",
            "description": "List all Swarmoo projects (id, name, primary_repo_path, safety_mode) for cross-project discovery and aggregation.",
            "inputSchema": {
                "type": "object",
                "properties": {},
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
        // JSON-RPC notifications carry no id and expect no response.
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

async fn handle_tool_call(id: Value, params: Value, ctx: &McpContext) -> Value {
    let name = match params.get("name").and_then(Value::as_str) {
        Some(n) => n,
        None => return rpc_error(id, -32602, "missing tool name".into()),
    };
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let op = match parse_collab_op(name, args) {
        Ok(op) => op,
        Err(msg) => return rpc_error(id, -32602, msg),
    };
    let (ipc_req, filter) = match op.plan_ipc(&ctx.collab_context()) {
        Ok(plan) => plan,
        Err(msg) => return rpc_error(id, -32602, msg),
    };

    let result = match IpcClient::request(&ctx.socket_path, &ipc_req).await {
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
        Ok(IpcResponse::Error { code, message }) => tool_result(
            json!({
                "status": "error",
                "code": code,
                "message": message,
            })
            .to_string(),
            true,
        ),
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
            let val = project_response(resp, filter);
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

fn parse_collab_op(tool: &str, args: Value) -> Result<CollabOp, String> {
    match tool {
        "bb_get" => {
            let a: BbGetArgs = parse_args(args)?;
            Ok(CollabOp::BbGet {
                namespace: a.namespace,
                project_id: a.project_id,
                key: a.key,
            })
        }
        "bb_cas_set" => {
            let a: BbCasSetArgs = parse_args(args)?;
            Ok(CollabOp::BbCasSet {
                namespace: a.namespace,
                key: a.key,
                expected_version: a.expected_version,
                value_json: a.value_json,
                updated_by: a.updated_by,
            })
        }
        "bb_search" => {
            let a: BbSearchArgs = parse_args(args)?;
            Ok(CollabOp::BbSearch {
                project_id: a.project_id,
                query: a.query,
                tier: a.tier,
                limit: a.limit,
            })
        }
        "inbox_send" => {
            let a: InboxSendArgs = parse_args(args)?;
            Ok(CollabOp::InboxSend {
                scope: a.scope,
                target_bot_id: a.target_bot_id,
                project_id: a.project_id,
                sender_id: a.sender_id,
                category: a.category,
                payload_json: a.payload_json,
                pow_evidence_json: a.pow_evidence_json,
                priority: a.priority,
            })
        }
        "inbox_list" => {
            let a: InboxListArgs = parse_args(args)?;
            Ok(CollabOp::InboxList {
                scope: a.scope.unwrap_or_else(|| "user".to_string()),
                project_id: a.project_id,
                bot_id: a.bot_id,
                status: a.status,
                limit: a.limit,
            })
        }
        "inbox_ack" => {
            let a: InboxAckArgs = parse_args(args)?;
            Ok(CollabOp::InboxResolve {
                item_id: a.item_id,
                approved: a.approved,
                note: a.note,
            })
        }
        "chat_post" => {
            let a: ChatPostArgs = parse_args(args)?;
            Ok(CollabOp::ChatPost {
                project_id: a.project_id,
                channel_id: a.channel_id,
                sender_id: a.sender_id,
                content: a.content,
            })
        }
        "chat_list" => {
            let a: ChatListArgs = parse_args(args)?;
            Ok(CollabOp::ChatList {
                project_id: a.project_id,
                channel_id: a.channel_id,
                limit: a.limit,
            })
        }
        "task_submit_pow" => {
            let a: TaskSubmitPowArgs = parse_args(args)?;
            Ok(CollabOp::TaskSubmitPow {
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
                },
            })
        }
        "bot_list" => {
            let a: ProjectFilterArgs = parse_args(args)?;
            Ok(CollabOp::BotList {
                project_id: a.project_id,
            })
        }
        "bot_spawn" => {
            let a: BotSpawnArgs = parse_args(args)?;
            Ok(CollabOp::BotSpawn {
                project_id: a.project_id,
                engine: a.engine,
                role: a.role,
                nickname: a.nickname,
                model_slot: a.model_slot,
                safety_mode: a.safety_mode,
                mcp_enabled: a.mcp_enabled,
                bare_profile: a.bare_profile,
                worktree_slug: a.worktree_slug,
                branch: a.branch,
            })
        }
        "task_create" => {
            let a: TaskCreateArgs = parse_args(args)?;
            Ok(CollabOp::TaskCreate {
                id: a.id,
                project_id: a.project_id,
                swarm_id: a.swarm_id,
                title: a.title,
                deps: a.deps.unwrap_or_default(),
                assignee_bot_id: a.assignee_bot_id,
                reviewer_bot_id: a.reviewer_bot_id,
                branch: a.branch,
                status: a.status,
            })
        }
        "task_list" => {
            let a: TaskListArgs = parse_args(args)?;
            Ok(CollabOp::TaskList {
                project_id: a.project_id,
                status: a.status,
                task_id: a.task_id,
                limit: a.limit,
                include_pow: a.include_pow.unwrap_or(false),
            })
        }
        "task_review" => {
            let a: TaskReviewArgs = parse_args(args)?;
            Ok(CollabOp::TaskReview {
                task_id: a.task_id,
                approved: a.approved,
                findings: a.findings,
            })
        }
        "project_list" => {
            let _: EmptyArgs = parse_args(args)?;
            Ok(CollabOp::ProjectList)
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|err| format!("invalid tool arguments: {err}"))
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
    deps: Option<Vec<String>>,
    assignee_bot_id: Option<String>,
    reviewer_bot_id: Option<String>,
    branch: Option<String>,
    status: Option<TaskStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskReviewArgs {
    task_id: String,
    approved: bool,
    findings: String,
}
