use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use swarmoo_core::{
    InboxCategory, InboxNew, InboxScope, IpcListener, IpcRequest, IpcResponse, PRIORITY_ADMIN,
    PowCommandResult, PowEvidence, SwarmooPaths, read_frame, write_frame,
};
use swarmoo_mcp::{McpContext, TOOL_NAMES, run_mcp_io, run_stdio_mcp};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn test_paths() -> (TempDir, SwarmooPaths) {
    let dir = TempDir::new().expect("tempdir");
    let paths = SwarmooPaths::from_home(dir.path());
    paths.ensure_dirs().expect("ensure dirs");
    (dir, paths)
}

async fn run_session(ctx: McpContext, requests: Vec<Value>) -> Vec<Value> {
    let (client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let server = tokio::spawn(async move {
        run_mcp_io(BufReader::new(server_in), server_out, ctx)
            .await
            .expect("mcp io loop");
    });

    let mut writer = client_in;
    for req in requests {
        let mut line = serde_json::to_string(&req).expect("serialize request");
        line.push('\n');
        writer.write_all(line.as_bytes()).await.expect("write line");
    }
    writer.shutdown().await.expect("shutdown stdin");

    let mut lines = BufReader::new(client_out).lines();
    let mut responses = Vec::new();
    while let Some(line) = lines.next_line().await.expect("read response line") {
        if !line.trim().is_empty() {
            responses.push(serde_json::from_str(&line).expect("parse response json"));
        }
    }

    server.await.expect("server task");
    responses
}

async fn spawn_mock_ipc(
    socket: PathBuf,
    handler: impl Fn(IpcRequest) -> IpcResponse + Send + Sync + 'static,
) -> (Arc<Mutex<Vec<IpcRequest>>>, tokio::task::JoinHandle<()>) {
    let listener = IpcListener::bind(&socket).await.expect("bind test ipc");
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);
    let handler = Arc::new(handler);

    let task = tokio::spawn(async move {
        loop {
            let Ok(mut stream) = listener.accept().await else {
                break;
            };
            let recorded = Arc::clone(&recorded_clone);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                while let Ok(Some(swarmoo_core::IpcFrame::Request { id, req })) =
                    read_frame::<_, swarmoo_core::IpcFrame>(&mut stream).await
                {
                    recorded.lock().unwrap().push(req.clone());
                    let resp = handler(req);
                    if write_frame(&mut stream, &swarmoo_core::IpcFrame::Response { id, resp })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    (recorded, task)
}

#[tokio::test]
async fn initialize_and_tools_list_expose_strictly_seven_locked_tools() {
    // Keep a compile-time signature check for the single-binary entrypoint.
    let _entrypoint: fn(SwarmooPaths) -> _ = run_stdio_mcp;

    let (_dir, paths) = test_paths();
    let ctx = McpContext::new(paths.ipc_socket(), Some("bot-1".into()), Some("proj-1".into()));

    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        ],
    )
    .await;

    // Notification must not produce a response.
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
    assert!(responses[0]["result"]["capabilities"]["tools"].is_object());
    assert_eq!(responses[1]["id"], 2);
    assert_eq!(responses[1]["result"], json!({}));

    let tools = responses[2]["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    let expected = [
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
    assert_eq!(names, expected);
    assert_eq!(TOOL_NAMES, expected);
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
}

#[tokio::test]
async fn tools_call_proxies_all_seven_tools_over_real_local_ipc_with_env_defaults() {
    let (_dir, paths) = test_paths();
    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::BbGet { namespace, key } => {
            IpcResponse::BlackboardEntry(Some(swarmoo_core::BlackboardEntry {
                namespace,
                key,
                version: 3,
                value_json: "{}".into(),
                updated_by: "bot-42".into(),
                updated_at: 1,
            }))
        }
        IpcRequest::BbCasSet {
            namespace,
            key,
            expected_version,
            value_json,
            updated_by,
        } => IpcResponse::BlackboardEntry(Some(swarmoo_core::BlackboardEntry {
            namespace,
            key,
            version: expected_version + 1,
            value_json,
            updated_by,
            updated_at: 2,
        })),
        IpcRequest::BbSearch { query, .. } => IpcResponse::SearchHits(vec![swarmoo_core::SearchHit {
            id: "hit-1".into(),
            tier: swarmoo_core::MemoryTier::Warm,
            ref_key: query,
            snippet: "matched".into(),
            score: 1.0,
        }]),
        IpcRequest::InboxSend(_) => IpcResponse::ack("inbox-1"),
        IpcRequest::InboxResolve { item_id, approved, .. } => {
            IpcResponse::ack(format!("{item_id}:{approved}"))
        }
        IpcRequest::ChatPost { channel_id, .. } => IpcResponse::ack(format!("msg-1:{channel_id}")),
        IpcRequest::TaskSubmitPow { task_id, .. } => {
            IpcResponse::ack(format!("{task_id}:ready_for_review"))
        }
        other => IpcResponse::Error {
            code: "unexpected".into(),
            message: format!("{other:?}"),
        },
    })
    .await;

    let ctx = McpContext::from_env_values(
        Some(paths.home().to_path_buf()),
        None,
        Some("bot-42".into()),
        Some("proj-9".into()),
    )
    .expect("context from env values");
    assert_eq!(ctx.socket_path, paths.ipc_socket());
    assert_eq!(ctx.bot_id.as_deref(), Some("bot-42"));
    assert_eq!(ctx.project_id.as_deref(), Some("proj-9"));

    let pow = PowEvidence {
        commands: vec![PowCommandResult {
            command: "cargo test".into(),
            exit_code: 0,
            summary: "ok".into(),
        }],
        diff_stat: "1 file changed".into(),
        notes: Some("verified".into()),
    };

    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"bb_get","arguments":{"namespace":"project:proj-9","key":"spec"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bb_cas_set","arguments":{"namespace":"project:proj-9","key":"spec","expected_version":3,"value_json":"{\"ok\":true}"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bb_search","arguments":{"query":"cas"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"inbox_send","arguments":{"scope":"user","category":"approval","payload_json":"{\"cmd\":\"git push\"}"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"inbox_ack","arguments":{"item_id":"inbox-1","approved":true,"note":"lgtm"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"chat_post","arguments":{"content":"slice complete"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"task_submit_pow","arguments":{"task_id":"task-7","pow":pow}}}),
        ],
    )
    .await;

    assert_eq!(responses.len(), 7);
    for (idx, resp) in responses.iter().enumerate() {
        assert_eq!(resp["id"], idx + 1);
        assert_eq!(resp["result"]["isError"], false, "response {idx}: {resp}");
    }

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 7);
    assert_eq!(
        seen[0],
        IpcRequest::BbGet {
            namespace: "project:proj-9".into(),
            key: "spec".into(),
        }
    );
    assert_eq!(
        seen[1],
        IpcRequest::BbCasSet {
            namespace: "project:proj-9".into(),
            key: "spec".into(),
            expected_version: 3,
            value_json: "{\"ok\":true}".into(),
            updated_by: "bot-42".into(),
        }
    );
    assert_eq!(
        seen[2],
        IpcRequest::BbSearch {
            project_id: "proj-9".into(),
            query: "cas".into(),
            tier: None,
            limit: 10,
        }
    );
    assert_eq!(
        seen[3],
        IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some("proj-9".into()),
            sender_bot_id: Some("bot-42".into()),
            category: InboxCategory::Approval,
            payload_json: "{\"cmd\":\"git push\"}".into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        })
    );
    assert_eq!(
        seen[4],
        IpcRequest::InboxResolve {
            item_id: "inbox-1".into(),
            approved: true,
            note: Some("lgtm".into()),
        }
    );
    assert_eq!(
        seen[5],
        IpcRequest::ChatPost {
            project_id: "proj-9".into(),
            channel_id: "main".into(),
            sender_id: "bot-42".into(),
            content: "slice complete".into(),
        }
    );
    assert_eq!(
        seen[6],
        IpcRequest::TaskSubmitPow {
            task_id: "task-7".into(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "ok".into(),
                }],
                diff_stat: "1 file changed".into(),
                notes: Some("verified".into()),
            },
        }
    );

    ipc_task.abort();
}

#[tokio::test]
async fn tools_call_surfaces_cas_conflict_ipc_error_and_jsonrpc_errors_faithfully() {
    let (_dir, paths) = test_paths();
    let (_recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::BbCasSet { .. } => IpcResponse::CasConflict {
            current_version: 7,
            current_value_json: "{\"v\":7}".into(),
        },
        IpcRequest::TaskSubmitPow { .. } => IpcResponse::Error {
            code: "pow_missing".into(),
            message: "commands required".into(),
        },
        _ => IpcResponse::ack("ok"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("bot-1".into()), Some("proj-1".into()));
    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"bb_cas_set","arguments":{"namespace":"n","key":"k","expected_version":1,"value_json":"{}"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_submit_pow","arguments":{"task_id":"t1","pow":{"commands":[],"diff_stat":""}}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nonexistent_tool","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"unknown/method"}),
        ],
    )
    .await;

    assert_eq!(responses.len(), 4);
    assert_eq!(responses[0]["result"]["isError"], true);
    let conflict_text = responses[0]["result"]["content"][0]["text"].as_str().unwrap();
    let conflict: Value = serde_json::from_str(conflict_text).unwrap();
    assert_eq!(conflict["status"], "cas_conflict");
    assert_eq!(conflict["current_version"], 7);
    assert_eq!(conflict["current_value_json"], "{\"v\":7}");

    assert_eq!(responses[1]["result"]["isError"], true);
    let err_text = responses[1]["result"]["content"][0]["text"].as_str().unwrap();
    let err_payload: Value = serde_json::from_str(err_text).unwrap();
    assert_eq!(err_payload["code"], "pow_missing");
    assert_eq!(err_payload["message"], "commands required");

    assert_eq!(responses[2]["error"]["code"], -32602);
    assert_eq!(responses[3]["error"]["code"], -32601);

    ipc_task.abort();
}

#[tokio::test]
async fn tools_call_supports_bot_and_task_orchestration_tools() {
    let (_dir, paths) = test_paths();
    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::GetSnapshot => IpcResponse::Snapshot(swarmoo_core::WorkspaceSnapshot {
            projects: vec![],
            bots: vec![
                swarmoo_core::Bot {
                    id: "b1".into(),
                    project_id: "proj-1".into(),
                    nickname: "Alice".into(),
                    avatar_id: "worker".into(),
                    engine: swarmoo_core::EngineKind::Codex,
                    role: swarmoo_core::BotRole::Worker,
                    model_slot: swarmoo_core::ModelSlot::Coder,
                    safety_mode: Some(swarmoo_core::SafetyMode::Tiered),
                    account_profile: None,
                    mcp_enabled: true,
                    state: swarmoo_core::BotState::Idle,
                    worktree_path: None,
                    bare_profile: true,
                },
                swarmoo_core::Bot {
                    id: "b-other".into(),
                    project_id: "proj-2".into(),
                    nickname: "Other".into(),
                    avatar_id: "worker".into(),
                    engine: swarmoo_core::EngineKind::Agy,
                    role: swarmoo_core::BotRole::Worker,
                    model_slot: swarmoo_core::ModelSlot::Coder,
                    safety_mode: Some(swarmoo_core::SafetyMode::Tiered),
                    account_profile: None,
                    mcp_enabled: true,
                    state: swarmoo_core::BotState::Idle,
                    worktree_path: None,
                    bare_profile: true,
                },
            ],
            tasks: vec![swarmoo_core::BlackboardTask {
                id: "t1".into(),
                project_id: "proj-1".into(),
                swarm_id: None,
                title: "Build".into(),
                deps: vec![],
                assignee_bot_id: Some("b1".into()),
                reviewer_bot_id: None,
                branch: None,
                status: swarmoo_core::TaskStatus::Pending,
                pow_status: None,
                pow_evidence_json: None,
                review_rounds: 0,
            }],
            user_inbox: vec![],
            quota: Default::default(),
            ledger: Default::default(),
            remote: Default::default(),
            config: Default::default(),
        }),
        IpcRequest::BotSpawn(spec) => IpcResponse::Bot(swarmoo_core::Bot {
            id: spec.id.unwrap_or_else(|| "b-new".into()),
            project_id: spec.project_id,
            nickname: spec.nickname.unwrap_or_else(|| "Bob".into()),
            avatar_id: "worker".into(),
            engine: spec.engine,
            role: spec.role,
            model_slot: spec.model_slot,
            safety_mode: spec.safety_mode,
            account_profile: None,
            mcp_enabled: spec.mcp_enabled,
            state: swarmoo_core::BotState::Idle,
            worktree_path: None,
            bare_profile: spec.bare_profile,
        }),
        IpcRequest::TaskUpsert(spec) => IpcResponse::Task(swarmoo_core::BlackboardTask {
            id: spec.id.unwrap_or_else(|| "t-new".into()),
            project_id: spec.project_id,
            swarm_id: spec.swarm_id,
            title: spec.title,
            deps: spec.deps,
            assignee_bot_id: spec.assignee_bot_id,
            reviewer_bot_id: spec.reviewer_bot_id,
            branch: spec.branch,
            status: spec.status.unwrap_or(swarmoo_core::TaskStatus::Pending),
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
        }),
        _ => IpcResponse::ack("reviewed"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("admin-1".into()), Some("proj-1".into()));
    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"bot_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bot_spawn","arguments":{"engine":"codex","role":"worker","nickname":"Bob"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"task_create","arguments":{"title":"Write run.sh","assignee_bot_id":"b1"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"task_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"task_review","arguments":{"task_id":"t1","approved":true,"findings":"ok"}}}),
        ],
    )
    .await;

    assert_eq!(responses.len(), 5);
    let bots: Vec<Value> = serde_json::from_str(responses[0]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(bots.len(), 1);
    assert_eq!(bots[0]["id"], "b1");
    let tasks: Vec<Value> = serde_json::from_str(responses[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], "t1");
    assert_eq!(responses[1]["result"]["isError"], false);
    assert_eq!(responses[2]["result"]["isError"], false);
    assert_eq!(responses[4]["result"]["isError"], false);

    let seen = recorded.lock().unwrap().clone();
    assert!(matches!(&seen[1], IpcRequest::BotSpawn(s) if s.project_id == "proj-1" && s.mcp_enabled));
    assert!(matches!(&seen[2], IpcRequest::TaskUpsert(t) if t.project_id == "proj-1" && t.title == "Write run.sh"));
    assert!(matches!(&seen[4], IpcRequest::TaskReviewVerdict { task_id, approved: true, .. } if task_id == "t1"));

    ipc_task.abort();
}

#[tokio::test]
async fn mcp_rejects_unknown_fields_and_proxies_inbox_list_and_chat_list() {
    let (_dir, paths) = test_paths();
    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::InboxList { .. } => IpcResponse::InboxItems(vec![]),
        IpcRequest::ChatList { .. } => IpcResponse::ChatMessages(vec![]),
        _ => IpcResponse::ack("ok"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("admin-1".into()), Some("proj-1".into()));
    let responses = run_session(
        ctx,
        vec![
            // Unknown field `target_bot` (CLI name) must be rejected with -32602 instead of silently dropped.
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inbox_send","arguments":{"scope":"bot","target_bot":"Cody","category":"request","payload_json":"{}"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"inbox_list","arguments":{"scope":"bot"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chat_list","arguments":{"channel_id":"main","limit":10}}}),
        ],
    )
    .await;

    assert_eq!(responses[0]["error"]["code"], -32602, "{}", responses[0]);
    assert!(
        responses[0]["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("unknown field"),
        "{}",
        responses[0]
    );
    assert_eq!(responses[1]["result"]["isError"], false, "{}", responses[1]);
    assert_eq!(responses[2]["result"]["isError"], false, "{}", responses[2]);

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(matches!(&seen[0], IpcRequest::InboxList { scope, project_id, bot_id } if scope == "bot" && project_id.as_deref() == Some("proj-1") && bot_id.is_none()));
    assert!(matches!(&seen[1], IpcRequest::ChatList { project_id, channel_id, limit } if project_id == "proj-1" && channel_id == "main" && *limit == 10));

    ipc_task.abort();
}

#[tokio::test]
async fn task_and_inbox_lists_bound_order_strip_historical_pow_and_expose_schema_enums() {
    let (_dir, paths) = test_paths();

    // Build 25 tasks: newest-first (as returned by SwarmooStore::list_tasks), mixing Done and active.
    let mut tasks = Vec::new();
    for i in (0..25).rev() {
        let status = match i {
            24 => swarmoo_core::TaskStatus::Done,
            5 => swarmoo_core::TaskStatus::ReadyForReview,
            3 => swarmoo_core::TaskStatus::Rework,
            _ => swarmoo_core::TaskStatus::Done,
        };
        tasks.push(swarmoo_core::BlackboardTask {
            id: format!("t-{i:02}"),
            project_id: "proj-1".into(),
            swarm_id: None,
            title: format!("Task {i}"),
            deps: vec![],
            assignee_bot_id: Some("b1".into()),
            reviewer_bot_id: None,
            branch: None,
            status,
            pow_status: Some("verified".into()),
            pow_evidence_json: Some(format!(r#"{{"task":{i}}}"#)),
            review_rounds: 0,
        });
    }

    // Build 25 inbox items with varied status and timestamps (intentionally unsorted input).
    let mut inbox_items = Vec::new();
    for i in 0..25 {
        let status = match i {
            2 | 20 => swarmoo_core::InboxStatus::Pending,
            _ => swarmoo_core::InboxStatus::Approved,
        };
        inbox_items.push(swarmoo_core::InboxItem {
            id: format!("inb-{i:02}"),
            scope: InboxScope::Bot,
            target_bot_id: Some("b1".into()),
            project_id: Some("proj-1".into()),
            category: InboxCategory::Request,
            payload_json: "{}".into(),
            pow_evidence_json: Some(format!(r#"{{"inb":{i}}}"#)),
            priority: 10,
            status,
            created_at: 1000 + i as i64,
        });
    }

    let (_recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), move |req| match req {
        IpcRequest::GetSnapshot => IpcResponse::Snapshot(swarmoo_core::WorkspaceSnapshot {
            projects: vec![],
            bots: vec![],
            tasks: tasks.clone(),
            user_inbox: vec![],
            quota: Default::default(),
            ledger: Default::default(),
            remote: Default::default(),
            config: Default::default(),
        }),
        IpcRequest::InboxList { .. } => IpcResponse::InboxItems(inbox_items.clone()),
        _ => IpcResponse::ack("ok"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("admin-1".into()), Some("proj-1".into()));
    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"task_list","arguments":{"status":"done","limit":3,"include_pow":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"task_list","arguments":{"task_id":"t-24"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"inbox_list","arguments":{"scope":"bot"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"inbox_list","arguments":{"scope":"bot","status":"pending","limit":1}}}),
        ],
    )
    .await;

    // Schema enums check.
    let tools = responses[0]["result"]["tools"].as_array().unwrap();
    let prop_enum = |tool: &str, prop: &str| -> Vec<String> {
        tools
            .iter()
            .find(|t| t["name"] == tool)
            .unwrap()["inputSchema"]["properties"][prop]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        prop_enum("inbox_send", "category"),
        ["decision", "approval", "blocker", "deliverable", "request", "error", "wake"]
    );
    assert_eq!(
        prop_enum("inbox_list", "status"),
        ["pending", "approved", "rejected", "resolved"]
    );
    assert_eq!(
        prop_enum("task_list", "status"),
        ["pending", "in_progress", "ready_for_review", "rework", "done", "blocked", "escalated"]
    );
    assert_eq!(
        prop_enum("bot_spawn", "engine"),
        ["claude_code", "codex", "agy", "open_code", "pi", "dsh_tui"]
    );
    assert_eq!(
        prop_enum("bot_spawn", "role"),
        ["admin", "planner", "worker", "reviewer"]
    );

    // Default task_list: <= 20, active-first, Done PoW stripped, ReadyForReview PoW preserved.
    let default_tasks: Vec<Value> =
        serde_json::from_str(responses[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(default_tasks.len(), 20);
    assert_eq!(default_tasks[0]["id"], "t-05");
    assert_eq!(default_tasks[1]["id"], "t-03");
    assert!(default_tasks[0]["pow_evidence_json"].is_string());
    assert!(default_tasks[1]["pow_evidence_json"].is_string());
    assert!(default_tasks[2]["pow_evidence_json"].is_null());
    assert_eq!(default_tasks[2]["pow_status"], "verified");

    // Filtered status=done limit=3 include_pow=true.
    let done_with_pow: Vec<Value> =
        serde_json::from_str(responses[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(done_with_pow.len(), 3);
    assert_eq!(done_with_pow[0]["id"], "t-24");
    assert!(done_with_pow[0]["pow_evidence_json"].is_string());

    // Single task_id lookup keeps pow_evidence_json even on Done task.
    let single_task: Vec<Value> =
        serde_json::from_str(responses[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(single_task.len(), 1);
    assert_eq!(single_task[0]["id"], "t-24");
    assert!(single_task[0]["pow_evidence_json"].is_string());

    // Default inbox_list: <= 20, Pending-first newest-first, historical PoW stripped.
    let default_inbox: Vec<Value> =
        serde_json::from_str(responses[4]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(default_inbox.len(), 20);
    assert_eq!(default_inbox[0]["id"], "inb-20");
    assert_eq!(default_inbox[1]["id"], "inb-02");
    assert!(default_inbox[0]["pow_evidence_json"].is_string());
    assert_eq!(default_inbox[2]["id"], "inb-24");
    assert!(default_inbox[2]["pow_evidence_json"].is_null());

    // Filtered status=pending limit=1.
    let pending_one: Vec<Value> =
        serde_json::from_str(responses[5]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pending_one.len(), 1);
    assert_eq!(pending_one[0]["id"], "inb-20");

    ipc_task.abort();
}

#[tokio::test]
async fn cross_project_discovery_aggregation_and_bb_get_project_shorthand() {
    let (_dir, paths) = test_paths();
    let projects = vec![
        swarmoo_core::Project {
            id: "proj-a".into(),
            name: "Alpha".into(),
            primary_repo_path: "/tmp/a".into(),
            readonly_repos: vec![],
            safety_mode: swarmoo_core::SafetyMode::Tiered,
            jrpg_theme: swarmoo_core::JrpgTheme::Office,
            template_source: None,
            config_json: "{}".into(),
        },
        swarmoo_core::Project {
            id: "proj-b".into(),
            name: "Beta".into(),
            primary_repo_path: "/tmp/b".into(),
            readonly_repos: vec![],
            safety_mode: swarmoo_core::SafetyMode::Yolo,
            jrpg_theme: swarmoo_core::JrpgTheme::Office,
            template_source: None,
            config_json: "{}".into(),
        },
    ];
    let bots = vec![
        swarmoo_core::Bot {
            id: "b-a".into(),
            project_id: "proj-a".into(),
            nickname: "Admin".into(),
            avatar_id: "admin".into(),
            engine: swarmoo_core::EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Admin,
            model_slot: swarmoo_core::ModelSlot::Planner,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            state: swarmoo_core::BotState::Idle,
            worktree_path: None,
            bare_profile: false,
        },
        swarmoo_core::Bot {
            id: "b-b".into(),
            project_id: "proj-b".into(),
            nickname: "Admin".into(),
            avatar_id: "admin".into(),
            engine: swarmoo_core::EngineKind::Codex,
            role: swarmoo_core::BotRole::Admin,
            model_slot: swarmoo_core::ModelSlot::Planner,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            state: swarmoo_core::BotState::Idle,
            worktree_path: None,
            bare_profile: false,
        },
    ];
    let tasks = vec![
        swarmoo_core::BlackboardTask {
            id: "t-a".into(),
            project_id: "proj-a".into(),
            swarm_id: None,
            title: "Alpha task".into(),
            deps: vec![],
            assignee_bot_id: Some("b-a".into()),
            reviewer_bot_id: None,
            branch: None,
            status: swarmoo_core::TaskStatus::InProgress,
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
        },
        swarmoo_core::BlackboardTask {
            id: "t-b".into(),
            project_id: "proj-b".into(),
            swarm_id: None,
            title: "Beta task".into(),
            deps: vec![],
            assignee_bot_id: Some("b-b".into()),
            reviewer_bot_id: None,
            branch: None,
            status: swarmoo_core::TaskStatus::Done,
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
        },
    ];

    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), move |req| match req {
        IpcRequest::GetSnapshot => IpcResponse::Snapshot(swarmoo_core::WorkspaceSnapshot {
            projects: projects.clone(),
            bots: bots.clone(),
            tasks: tasks.clone(),
            user_inbox: vec![],
            quota: Default::default(),
            ledger: Default::default(),
            remote: Default::default(),
            config: Default::default(),
        }),
        IpcRequest::BbGet { namespace, key } => {
            IpcResponse::BlackboardEntry(Some(swarmoo_core::BlackboardEntry {
                namespace,
                key,
                version: 1,
                value_json: "{\"ok\":true}".into(),
                updated_by: "b-a".into(),
                updated_at: 1,
            }))
        }
        _ => IpcResponse::ack("ok"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("b-a".into()), Some("proj-a".into()));
    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"project_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bot_list","arguments":{"project_id":"all"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bot_list","arguments":{"project_id":"Beta"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"task_list","arguments":{"project_id":"all"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"bb_get","arguments":{"project_id":"proj-b","key":"spec"}}}),
        ],
    )
    .await;

    let plist: Vec<Value> =
        serde_json::from_str(responses[0]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(plist.len(), 2);
    assert_eq!(plist[0]["id"], "proj-a");
    assert_eq!(plist[1]["name"], "Beta");

    let all_bots: Vec<Value> =
        serde_json::from_str(responses[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(all_bots.len(), 2);

    let beta_bots: Vec<Value> =
        serde_json::from_str(responses[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(beta_bots.len(), 1);
    assert_eq!(beta_bots[0]["id"], "b-b");

    let all_tasks: Vec<Value> =
        serde_json::from_str(responses[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(all_tasks.len(), 2);
    assert_eq!(all_tasks[0]["id"], "t-a");

    let seen = recorded.lock().unwrap().clone();
    assert!(matches!(
        &seen[4],
        IpcRequest::BbGet { namespace, key } if namespace == "project:proj-b" && key == "spec"
    ));

    ipc_task.abort();
}
