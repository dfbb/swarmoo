use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use swarmoo_core::{
    AssetLayer, BlackboardTask, Bot, BotRole, BotState, DEFAULT_LIST_LIMIT, EngineKind,
    InboxCategory, InboxItem, InboxNew, InboxScope, InboxStatus, IpcListener, IpcRequest,
    IpcResponse, ModelSlot, PRIORITY_ADMIN, PowCommandResult, PowEvidence, Project,
    ResolvedSkillEntry, ReviewSeverity, RiskLane, SafetyMode, SkillActivationMode, SwarmooPaths,
    TaskExecutionMode, TaskStatus, read_frame, write_frame,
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

fn make_task(id: &str, project_id: &str, status: TaskStatus, lane: RiskLane) -> BlackboardTask {
    BlackboardTask {
        id: id.into(),
        project_id: project_id.into(),
        swarm_id: None,
        title: format!("Task {id}"),
        description: String::new(),
        deps: vec![],
        lane,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: Some("b1".into()),
        branch: None,
        status,
        pow_status: Some("verified".into()),
        pow_evidence_json: Some(format!(r#"{{"task":"{id}"}}"#)),
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
    }
}

#[tokio::test]
async fn initialize_and_tools_list_expose_strictly_seventeen_locked_tools() {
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

    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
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
        "skill_list",
        "skill_read",
    ];
    assert_eq!(names, expected);
    assert_eq!(TOOL_NAMES, expected);
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }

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
        [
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
    );
    assert_eq!(prop_enum("task_list", "lane"), ["fast", "standard", "full"]);
    assert_eq!(
        prop_enum("task_create", "execution_mode"),
        ["single", "race"]
    );
    assert_eq!(
        prop_enum("bot_spawn", "engine"),
        ["claude_code", "codex", "agy", "open_code", "pi", "dsh_tui"]
    );
    assert_eq!(
        prop_enum("bot_spawn", "role"),
        ["admin", "planner", "worker", "reviewer"]
    );
}

#[tokio::test]
async fn tools_call_proxies_core_collab_tools_over_real_local_ipc_with_env_defaults() {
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
            IpcResponse::ack(format!("{task_id}:ratcheting"))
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

    let pow = json!({
        "commands": [{ "command": "cargo test", "exit_code": 0, "summary": "ok" }],
        "diff_stat": "1 file changed",
        "notes": "verified"
    });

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
        assert_eq!(resp["result"]["isError"], false, "response {idx}: {resp}");
    }

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(
        seen[2],
        IpcRequest::BbSearch {
            project_id: "proj-9".into(),
            query: "cas".into(),
            tier: None,
            limit: DEFAULT_LIST_LIMIT,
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
                ratchets: vec![],
            },
        }
    );

    ipc_task.abort();
}

#[tokio::test]
async fn skill_list_skill_read_and_structured_task_review_pass_worker_attribution() {
    let (_dir, paths) = test_paths();
    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::SkillListForContext { .. } => {
            IpcResponse::SkillsForContext(vec![ResolvedSkillEntry {
                id: "check-changed".into(),
                layer: AssetLayer::Builtin,
                version: 1,
                mode: SkillActivationMode::OnDemand,
                description: "Run scoped checks".into(),
                stripped_body: "SHOULD NOT LEAK IN LIST".into(),
                root_dir: None,
            }])
        }
        IpcRequest::SkillRead {
            skill_id, subpath, ..
        } => IpcResponse::SkillFile {
            skill_id,
            subpath: subpath.unwrap_or_else(|| "SKILL.md".into()),
            content: "# Check Changed\nFull instructions.".into(),
        },
        IpcRequest::TaskReviewSubmit { task_id, .. } => {
            IpcResponse::Task(make_task(&task_id, "proj-1", TaskStatus::Rework, RiskLane::Standard))
        }
        other => IpcResponse::Error {
            code: "unexpected".into(),
            message: format!("{other:?}"),
        },
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("bot-1".into()), Some("proj-1".into()))
        .with_worker_env(Some("a".repeat(64)), Some("run-99".into()));

    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"skill_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"skill_read","arguments":{"skill_id":"check-changed","subpath":"SKILL.md"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"task_review","arguments":{
                "task_id":"t-1",
                "summary":"Found one blocker and one nit",
                "winner_candidate":"a",
                "findings":[
                    {"severity":"blocker","file":"src/lib.rs","line":42,"rationale":"missing bounds check"},
                    {"severity":"nit","rationale":"consider renaming helper"}
                ]
            }}}),
            // Invalid blocker missing file/line must fail with -32602 before IPC.
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"task_review","arguments":{
                "task_id":"t-1",
                "summary":"bad blocker",
                "findings":[{"severity":"blocker","rationale":"no location"}]
            }}}),
            // Unknown field rejected by deny_unknown_fields.
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"skill_read","arguments":{"skill_id":"x","bogus":true}}}),
        ],
    )
    .await;

    assert_eq!(responses[0]["result"]["isError"], false, "{}", responses[0]);
    let list_json: Vec<Value> =
        serde_json::from_str(responses[0]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(list_json.len(), 1);
    assert_eq!(list_json[0]["skill_id"], "check-changed");
    assert!(list_json[0].get("stripped_body").is_none());

    assert_eq!(responses[1]["result"]["isError"], false, "{}", responses[1]);
    let read_json: Value =
        serde_json::from_str(responses[1]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(read_json["skill_id"], "check-changed");
    assert!(read_json["content"].as_str().unwrap().contains("Full instructions"));

    assert_eq!(responses[2]["result"]["isError"], false, "{}", responses[2]);
    assert_eq!(responses[3]["error"]["code"], -32602, "{}", responses[3]);
    assert_eq!(responses[4]["error"]["code"], -32602, "{}", responses[4]);

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    assert_eq!(
        seen[0],
        IpcRequest::SkillListForContext {
            project_id: Some("proj-1".into()),
            bot_id: Some("bot-1".into()),
            run_id: Some("run-99".into()),
            bundle_hash: Some("a".repeat(64)),
        }
    );
    assert_eq!(
        seen[1],
        IpcRequest::SkillRead {
            skill_id: "check-changed".into(),
            subpath: Some("SKILL.md".into()),
            project_id: Some("proj-1".into()),
            caller_id: Some("run-99".into()),
            bundle_hash: Some("a".repeat(64)),
        }
    );
    assert!(matches!(
        &seen[2],
        IpcRequest::TaskReviewSubmit { task_id, reviewer_id, winner_candidate, findings, .. }
            if task_id == "t-1"
            && reviewer_id.as_deref() == Some("run-99")
            && winner_candidate.as_deref() == Some("a")
            && findings.len() == 2
            && findings[0].severity == ReviewSeverity::Blocker
            && findings[0].file.as_deref() == Some("src/lib.rs")
            && findings[0].line == Some(42)
            && findings[1].severity == ReviewSeverity::Nit
    ));

    ipc_task.abort();
}

#[tokio::test]
async fn task_create_task_list_bot_list_project_list_and_error_passthrough() {
    let (_dir, paths) = test_paths();
    let (recorded, ipc_task) = spawn_mock_ipc(paths.ipc_socket(), |req| match req {
        IpcRequest::ProjectList => IpcResponse::Projects(vec![Project {
            id: "proj-1".into(),
            name: "Alpha".into(),
            primary_repo_path: "/tmp/a".into(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: swarmoo_core::JrpgTheme::Office,
            template_source: None,
            config_json: json!({}),
        }]),
        IpcRequest::BotList { .. } => IpcResponse::Bots(vec![Bot {
            id: "b1".into(),
            project_id: "proj-1".into(),
            nickname: "Alice".into(),
            avatar_id: "worker".into(),
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: None,
            mcp_enabled: true,
            state: BotState::Idle,
            worktree_path: None,
            bare_profile: true,
        }]),
        IpcRequest::TaskUpsert(spec) => IpcResponse::Task(make_task(
            spec.id.as_deref().unwrap_or("t-new"),
            &spec.project_id,
            TaskStatus::Pending,
            spec.lane,
        )),
        IpcRequest::TaskList { .. } => IpcResponse::Tasks(vec![
            make_task("t-active", "proj-1", TaskStatus::Reviewing, RiskLane::Full),
            make_task("t-done", "proj-1", TaskStatus::Done, RiskLane::Fast),
        ]),
        IpcRequest::InboxList { .. } => IpcResponse::InboxItems(vec![
            InboxItem {
                id: "i-pending".into(),
                scope: InboxScope::Bot,
                target_bot_id: Some("b1".into()),
                project_id: Some("proj-1".into()),
                category: InboxCategory::Request,
                status: InboxStatus::Pending,
                payload_json: "{}".into(),
                pow_evidence_json: Some("{\"keep\":true}".into()),
                priority: 10,
                created_at: 2,
            },
            InboxItem {
                id: "i-done".into(),
                scope: InboxScope::Bot,
                target_bot_id: Some("b1".into()),
                project_id: Some("proj-1".into()),
                category: InboxCategory::Request,
                status: InboxStatus::Approved,
                payload_json: "{}".into(),
                pow_evidence_json: Some("{\"strip\":true}".into()),
                priority: 10,
                created_at: 1,
            },
        ]),
        IpcRequest::BbCasSet { .. } => IpcResponse::CasConflict {
            current_version: 7,
            current_value_json: "{\"v\":7}".into(),
        },
        IpcRequest::BotSpawn(spec) => IpcResponse::Bot(Bot {
            id: "b-new".into(),
            project_id: spec.project_id,
            nickname: spec.nickname.unwrap_or_else(|| "Bob".into()),
            avatar_id: "worker".into(),
            engine: spec.engine,
            role: spec.role,
            model_slot: spec.model_slot,
            safety_mode: spec.safety_mode,
            account_profile: None,
            mcp_enabled: spec.mcp_enabled,
            state: BotState::Idle,
            worktree_path: None,
            bare_profile: spec.bare_profile,
        }),
        _ => IpcResponse::ack("ok"),
    })
    .await;

    let ctx = McpContext::new(paths.ipc_socket(), Some("admin-1".into()), Some("proj-1".into()));
    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"project_list","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bot_list","arguments":{"project_id":"all"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"task_create","arguments":{
                "title":"Hard migration",
                "description":"Schema v2",
                "lane":"full",
                "execution_mode":"race",
                "scope":"store",
                "write_allowlist":["crates/swarmoo-store/**"],
                "scenarios":["critical-full"],
                "spec_key":"spec/v2",
                "deps":["t-0"]
            }}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"task_list","arguments":{"lane":"full"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"inbox_list","arguments":{"scope":"bot"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"bb_cas_set","arguments":{"namespace":"n","key":"k","expected_version":1,"value_json":"{}"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"bot_spawn","arguments":{"engine":"codex","role":"worker","nickname":"Bob"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"inbox_send","arguments":{"scope":"bot","category":"request","payload_json":"{}"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"nonexistent","arguments":{}}}),
        ],
    )
    .await;

    assert_eq!(responses[0]["result"]["isError"], false);
    assert_eq!(responses[1]["result"]["isError"], false);
    assert_eq!(responses[2]["result"]["isError"], false);

    let tasks: Vec<Value> =
        serde_json::from_str(responses[3]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert!(tasks[0]["pow_evidence_json"].is_string());
    assert!(tasks[1]["pow_evidence_json"].is_null());

    let inbox: Vec<Value> =
        serde_json::from_str(responses[4]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert!(inbox[0]["pow_evidence_json"].is_string());
    assert!(inbox[1]["pow_evidence_json"].is_null());

    assert_eq!(responses[5]["result"]["isError"], true);
    let conflict: Value =
        serde_json::from_str(responses[5]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(conflict["status"], "cas_conflict");

    assert_eq!(responses[6]["result"]["isError"], false);
    assert_eq!(responses[7]["error"]["code"], -32602);
    assert_eq!(responses[8]["error"]["code"], -32602);

    let seen = recorded.lock().unwrap().clone();
    assert!(matches!(&seen[1], IpcRequest::BotList { project_id: None }));
    assert!(matches!(
        &seen[2],
        IpcRequest::TaskUpsert(spec)
            if spec.lane == RiskLane::Full
            && spec.execution_mode == TaskExecutionMode::Race
            && spec.scope.as_deref() == Some("store")
            && spec.spec_key.as_deref() == Some("spec/v2")
            && spec.scenarios == vec!["critical-full"]
    ));
    assert!(matches!(
        &seen[3],
        IpcRequest::TaskList { lane: Some(RiskLane::Full), .. }
    ));

    ipc_task.abort();
}
