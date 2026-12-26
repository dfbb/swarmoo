use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use swarmoo_core::{
    InboxCategory, InboxNew, InboxScope, IpcClient, IpcRequest, IpcResponse, PRIORITY_WORKER,
    PowEvidence, SwarmooPaths,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub const TOOL_NAMES: [&str; 7] = [
    "bb_get",
    "bb_cas_set",
    "bb_search",
    "inbox_send",
    "inbox_ack",
    "chat_post",
    "task_submit_pow",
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
            "description": "Read a versioned Blackboard entry by namespace and key.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "namespace": { "type": "string" },
                    "key": { "type": "string" }
                },
                "required": ["namespace", "key"]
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
                "required": ["namespace", "key", "expected_version", "value_json"]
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
                "required": ["query"]
            }
        },
        {
            "name": "inbox_send",
            "description": "Post a new item into the User or Bot Inbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["user", "bot"] },
                    "target_bot_id": { "type": "string" },
                    "project_id": { "type": "string" },
                    "category": { "type": "string" },
                    "payload_json": { "type": "string" },
                    "pow_evidence_json": { "type": "string" },
                    "priority": { "type": "integer" }
                },
                "required": ["scope", "category", "payload_json"]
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
                "required": ["item_id", "approved"]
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
                "required": ["content"]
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
                                    "required": ["command", "exit_code", "summary"]
                                }
                            },
                            "diff_stat": { "type": "string" },
                            "notes": { "type": "string" }
                        },
                        "required": ["commands", "diff_stat"]
                    }
                },
                "required": ["task_id", "pow"]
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

    let ipc_req = match build_ipc_request(name, args, ctx) {
        Ok(req) => req,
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
            let val = resp.to_payload_json();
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

fn build_ipc_request(tool: &str, args: Value, ctx: &McpContext) -> Result<IpcRequest, String> {
    match tool {
        "bb_get" => {
            let a: BbGetArgs = parse_args(args)?;
            Ok(IpcRequest::BbGet {
                namespace: a.namespace,
                key: a.key,
            })
        }
        "bb_cas_set" => {
            let a: BbCasSetArgs = parse_args(args)?;
            let updated_by = a
                .updated_by
                .or_else(|| ctx.bot_id.clone())
                .ok_or_else(|| "missing updated_by and SWARMOO_BOT_ID is unset".to_string())?;
            Ok(IpcRequest::BbCasSet {
                namespace: a.namespace,
                key: a.key,
                expected_version: a.expected_version,
                value_json: a.value_json,
                updated_by,
            })
        }
        "bb_search" => {
            let a: BbSearchArgs = parse_args(args)?;
            let project_id = a
                .project_id
                .or_else(|| ctx.project_id.clone())
                .ok_or_else(|| "missing project_id and SWARMOO_PROJECT_ID is unset".to_string())?;
            Ok(IpcRequest::BbSearch {
                project_id,
                query: a.query,
                tier: a.tier,
                limit: a.limit.unwrap_or(10),
            })
        }
        "inbox_send" => {
            let a: InboxSendArgs = parse_args(args)?;
            Ok(IpcRequest::InboxSend(InboxNew {
                scope: a.scope,
                target_bot_id: a.target_bot_id,
                project_id: a.project_id.or_else(|| ctx.project_id.clone()),
                category: a.category,
                payload_json: a.payload_json,
                pow_evidence_json: a.pow_evidence_json,
                priority: a.priority.unwrap_or(PRIORITY_WORKER),
            }))
        }
        "inbox_ack" => {
            let a: InboxAckArgs = parse_args(args)?;
            Ok(IpcRequest::InboxResolve {
                item_id: a.item_id,
                approved: a.approved,
                note: a.note,
            })
        }
        "chat_post" => {
            let a: ChatPostArgs = parse_args(args)?;
            let project_id = a
                .project_id
                .or_else(|| ctx.project_id.clone())
                .ok_or_else(|| "missing project_id and SWARMOO_PROJECT_ID is unset".to_string())?;
            let sender_id = a
                .sender_id
                .or_else(|| ctx.bot_id.clone())
                .ok_or_else(|| "missing sender_id and SWARMOO_BOT_ID is unset".to_string())?;
            Ok(IpcRequest::ChatPost {
                project_id,
                channel_id: a.channel_id.unwrap_or_else(|| "main".to_string()),
                sender_id,
                content: a.content,
            })
        }
        "task_submit_pow" => {
            let a: TaskSubmitPowArgs = parse_args(args)?;
            Ok(IpcRequest::TaskSubmitPow {
                task_id: a.task_id,
                pow: a.pow,
            })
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
struct BbGetArgs {
    namespace: String,
    key: String,
}

#[derive(Deserialize)]
struct BbCasSetArgs {
    namespace: String,
    key: String,
    expected_version: u64,
    value_json: String,
    updated_by: Option<String>,
}

#[derive(Deserialize)]
struct BbSearchArgs {
    project_id: Option<String>,
    query: String,
    tier: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct InboxSendArgs {
    scope: InboxScope,
    target_bot_id: Option<String>,
    project_id: Option<String>,
    category: InboxCategory,
    payload_json: String,
    pow_evidence_json: Option<String>,
    priority: Option<i32>,
}

#[derive(Deserialize)]
struct InboxAckArgs {
    item_id: String,
    approved: bool,
    note: Option<String>,
}

#[derive(Deserialize)]
struct ChatPostArgs {
    project_id: Option<String>,
    channel_id: Option<String>,
    sender_id: Option<String>,
    content: String,
}

#[derive(Deserialize)]
struct TaskSubmitPowArgs {
    task_id: String,
    pow: PowEvidence,
}
