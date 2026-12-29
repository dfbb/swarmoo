use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use swarmoo_core::{
    AssetLayer, AuditLayer, AuditSnapshotRef, AuditVerdict, BlackboardTask, Bot, BotRole, BotState,
    DEFAULT_LIST_LIMIT, DeterministicTruthLayer, DistillerStatus, EnforcedRunPolicy, EngineKind,
    GenerationHandoff, HandoffKind, InboxCategory, InboxItem, InboxNew, InboxScope, InboxStatus,
    IpcListener, IpcRequest, IpcResponse, ModelSlot, OrchestrationConfig, OrchestrationRunDetail,
    OrchestrationRunStatus, OrchestrationRunSummary, OrchestrationStrategy,
    OrchestrationStrategyInput, PRIORITY_ADMIN, PlanProposal, PowCommandResult, PowEvidence,
    Project, ResolvedCapabilityBundle, ResolvedSkillEntry, ReviewSeverity, RiskLane, SafetyMode,
    SkillActivationMode, SwarmBusKind, SwarmBusMessage, SwarmooPaths, TaskExecutionMode,
    TaskStatus, read_frame, write_frame,
};
use swarmoo_mcp::{McpContext, TOOL_NAMES, run_mcp_io, run_stdio_mcp};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn write_test_bundle(bundles_dir: &std::path::Path, hash: &str, allowed_tools: &[&str]) {
    std::fs::create_dir_all(bundles_dir).expect("create bundles dir");
    let bundle = ResolvedCapabilityBundle {
        bundle_hash: hash.to_string(),
        prompt_id: "worker".into(),
        prompt_version: 1,
        prompt_layer: AssetLayer::Builtin,
        prompt_body: String::new(),
        always_skills: vec![],
        on_demand_skills: vec![],
        effective_lane: RiskLane::Standard,
        ratchets: vec![],
        policy: EnforcedRunPolicy {
            model_slot: ModelSlot::Coder,
            read_only: false,
            allowed_swarmoo_tools: allowed_tools.iter().map(|s| (*s).to_string()).collect(),
        },
    };
    let path = bundles_dir.join(format!("{hash}.json"));
    std::fs::write(path, serde_json::to_vec(&bundle).expect("serialize bundle"))
        .expect("write bundle json");
}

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

async fn spawn_mock_ipc_with_tokens(
    socket: PathBuf,
    handler: impl Fn(IpcRequest, Option<String>) -> IpcResponse + Send + Sync + 'static,
) -> (
    Arc<Mutex<Vec<(IpcRequest, Option<String>)>>>,
    tokio::task::JoinHandle<()>,
) {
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
                while let Ok(Some(swarmoo_core::IpcFrame::Request {
                    id,
                    req,
                    worker_token,
                })) = read_frame::<_, swarmoo_core::IpcFrame>(&mut stream).await
                {
                    recorded.lock().unwrap().push((req.clone(), worker_token.clone()));
                    let resp = handler(req, worker_token);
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
                while let Ok(Some(swarmoo_core::IpcFrame::Request { id, req, .. })) =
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
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    }
}

#[tokio::test]
async fn initialize_and_tools_list_expose_strictly_twenty_five_worker_safe_tools() {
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
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"orchestration_start","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"orchestration_control","arguments":{}}}),
        ],
    )
    .await;

    assert_eq!(responses.len(), 5);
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
        "orchestration_list",
        "orchestration_status",
        "orchestration_propose_plan",
        "orchestration_audit_submit",
        "orchestration_handoff_get",
        "swarm_bus_post",
        "swarm_bus_read",
        "swarm_bus_ack",
    ];
    assert_eq!(names.len(), 25);
    assert_eq!(names, expected);
    assert_eq!(TOOL_NAMES, expected);
    assert!(!names.contains(&"orchestration_start"));
    assert!(!names.contains(&"orchestration_control"));
    for tool in tools {
        assert!(tool["description"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }

    assert_eq!(responses[3]["error"]["code"], -32602);
    assert!(
        responses[3]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );
    assert_eq!(responses[4]["error"]["code"], -32602);
    assert!(
        responses[4]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );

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
    assert_eq!(
        prop_enum("orchestration_list", "strategy"),
        ["boost", "swarm", "teamwork", "goal"]
    );
    assert_eq!(
        prop_enum("orchestration_list", "status"),
        [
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
    );
    assert_eq!(
        prop_enum("orchestration_audit_submit", "layer"),
        ["spec_conformance", "adversarial_audit", "challenge"]
    );
    assert_eq!(
        prop_enum("swarm_bus_post", "kind"),
        [
            "assign",
            "progress",
            "done",
            "challenge",
            "handover",
            "stall_alert",
            "escalation"
        ]
    );
    let propose_schema = &tools
        .iter()
        .find(|t| t["name"] == "orchestration_propose_plan")
        .unwrap()["inputSchema"]["properties"]["proposal"];
    assert_eq!(propose_schema["additionalProperties"], false);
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

    let bundle_hash = "a".repeat(64);
    write_test_bundle(
        &paths.bundles_dir(),
        &bundle_hash,
        &["skill_list", "skill_read", "task_review"],
    );
    let ctx = McpContext::new(paths.ipc_socket(), Some("bot-1".into()), Some("proj-1".into()))
        .with_bundles_dir(Some(paths.bundles_dir()))
        .with_worker_env(Some(bundle_hash), Some("run-99".into()));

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

fn sample_run_summary(id: &str) -> OrchestrationRunSummary {
    OrchestrationRunSummary {
        id: id.into(),
        project_id: "proj-1".into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: "Ship orchestration".into(),
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        pause_reason: None,
        stop_reason: None,
        branch: Some("orch/run-1".into()),
        landing_status: None,
        current_round: 1,
        current_generation: 1,
        milestones_completed: 0,
        milestones_total: 1,
        total_input_tokens: 100,
        total_output_tokens: 50,
        created_at: 10,
        updated_at: 11,
        finished_at: None,
    }
}

#[tokio::test]
async fn eight_orchestration_tools_forward_worker_token_on_all_calls_and_preserve_error_codes() {
    let (_dir, paths) = test_paths();
    let expected_token = "tok-".to_string() + &"a".repeat(60);
    let (recorded, ipc_task) = spawn_mock_ipc_with_tokens(paths.ipc_socket(), |req, tok| match req {
        IpcRequest::OrchestrationList { .. } => {
            IpcResponse::OrchestrationRuns(vec![sample_run_summary("orch-1")])
        }
        IpcRequest::OrchestrationGet { run_id } => {
            IpcResponse::OrchestrationRun(OrchestrationRunDetail {
                summary: sample_run_summary(&run_id),
                constraints: vec!["no secrets".into()],
                paused_cursor_json: None,
                audit_config_version: 1,
                config: OrchestrationConfig::default(),
                base_commit_sha: None,
                best_verified_commit_sha: None,
                consecutive_plateau_rounds: 0,
                last_diff_digest: None,
                external_artifacts_dir: None,
                milestones: vec![],
                generations: vec![],
                latest_handoff: None,
                audit_verdicts: vec![],
                proposed_ratchets: vec![],
                worker_runs: vec![],
            })
        }
        IpcRequest::OrchestrationProposePlan { .. } => IpcResponse::Error {
            code: "immutable_completed_milestone".into(),
            message: "milestone ms-1 is already completed".into(),
        },
        IpcRequest::OrchestrationAuditSubmit {
            run_id,
            milestone_scope,
            layer,
            approved,
            summary,
            findings,
            winner_candidate,
        } => {
            if layer == AuditLayer::DeterministicRatchet {
                IpcResponse::Error {
                    code: "untrusted_audit_origin".into(),
                    message: "Layer 1 verdicts are strictly Daemon-internal".into(),
                }
            } else {
                IpcResponse::AuditVerdict(AuditVerdict {
                    id: "av-1".into(),
                    run_id,
                    milestone_scope,
                    audit_attempt: 1,
                    layer,
                    snapshot: AuditSnapshotRef {
                        audited_diff_digest: "d".repeat(64),
                        audited_base_commit_sha: None,
                        audit_config_version: 1,
                    },
                    superseded: false,
                    auditor_run_id: Some("wr-aud".into()),
                    auditor_engine: Some(EngineKind::Codex),
                    approved,
                    winner_candidate,
                    summary,
                    findings,
                    evidence_json: json!({}),
                    created_at: 12,
                })
            }
        }
        IpcRequest::OrchestrationHandoffGet { run_id, .. } => {
            IpcResponse::GenerationHandoff(Some(GenerationHandoff {
                id: "ho-1".into(),
                run_id: run_id.clone(),
                generation_from: 1,
                generation_to: 2,
                handoff_kind: HandoffKind::GenerationRotation,
                format_version: 1,
                truth: DeterministicTruthLayer {
                    format_version: 1,
                    run_id,
                    generation_from: 1,
                    generation_to: 2,
                    handoff_kind: HandoffKind::GenerationRotation,
                    immutable_goal: "Ship".into(),
                    hard_constraints: vec![],
                    completed_milestone_ids: Default::default(),
                    completed_task_ids: Default::default(),
                    remaining_milestone_ids: Default::default(),
                    remaining_task_ids: Default::default(),
                    branch: None,
                    base_commit_sha: None,
                    head_commit_sha: None,
                    checkpoint_commits: vec![],
                    git_diff_stat: String::new(),
                    diff_digest: String::new(),
                    ratchet_ledger: vec![],
                    audit_ledger: vec![],
                },
                truth_sha256: "b".repeat(64),
                distilled: None,
                distiller_status: DistillerStatus::Skipped,
                created_at: 13,
            }))
        }
        IpcRequest::SwarmBusPost {
            run_id,
            channel,
            kind,
            content,
            mentions,
            reply_to_seq,
            requires_ack,
        } => IpcResponse::SwarmBusMessage(SwarmBusMessage {
            run_id,
            seq: 4,
            channel: channel.unwrap_or_else(|| "general".into()),
            sender_id: "wr-1".into(),
            kind,
            content,
            mentions,
            reply_to_seq,
            requires_ack: requires_ack.unwrap_or_else(|| kind.default_requires_ack()),
            acked_by: vec![],
            created_at: 14,
        }),
        IpcRequest::SwarmBusRead { run_id, .. } => {
            IpcResponse::SwarmBusMessages(vec![SwarmBusMessage {
                run_id,
                seq: 4,
                channel: "general".into(),
                sender_id: "wr-1".into(),
                kind: SwarmBusKind::Challenge,
                content: "check edge".into(),
                mentions: vec!["@all".into()],
                reply_to_seq: None,
                requires_ack: true,
                acked_by: vec![],
                created_at: 14,
            }])
        }
        IpcRequest::SwarmBusAck { run_id, seq } => IpcResponse::SwarmBusMessage(SwarmBusMessage {
            run_id,
            seq,
            channel: "general".into(),
            sender_id: "wr-1".into(),
            kind: SwarmBusKind::Challenge,
            content: "check edge".into(),
            mentions: vec![],
            reply_to_seq: None,
            requires_ack: true,
            acked_by: vec![],
            created_at: 14,
        }),
        IpcRequest::InboxResolve { .. } if tok.is_some() => IpcResponse::Error {
            code: "forbidden_worker_action".into(),
            message: "workers cannot resolve User Inbox items".into(),
        },
        other => IpcResponse::Error {
            code: "unexpected".into(),
            message: format!("{other:?}"),
        },
    })
    .await;

    let bundle_hash = "c".repeat(64);
    write_test_bundle(
        &paths.bundles_dir(),
        &bundle_hash,
        &[
            "orchestration_list",
            "orchestration_status",
            "orchestration_propose_plan",
            "orchestration_audit_submit",
            "orchestration_handoff_get",
            "swarm_bus_post",
            "swarm_bus_read",
            "swarm_bus_ack",
            "inbox_ack",
        ],
    );
    let ctx = McpContext::new(paths.ipc_socket(), Some("bot-1".into()), Some("proj-1".into()))
        .with_bundles_dir(Some(paths.bundles_dir()))
        .with_worker_env(Some(bundle_hash), Some("wr-1".into()))
        .with_worker_token(Some(expected_token.clone()));
    assert_eq!(ctx.bundles_dir.as_deref(), Some(paths.bundles_dir().as_path()));
    assert_eq!(ctx.worker_token.as_deref(), Some(expected_token.as_str()));

    let from_env = McpContext::from_env_values(
        Some(paths.home().to_path_buf()),
        None,
        Some("bot-1".into()),
        Some("proj-1".into()),
    )
    .expect("from_env_values");
    assert_eq!(
        from_env.bundles_dir.as_deref(),
        Some(paths.bundles_dir().as_path())
    );

    let responses = run_session(
        ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{"strategy":"goal","status":"running"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"orchestration_status","arguments":{"run_id":"orch-1"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"orchestration_propose_plan","arguments":{"run_id":"orch-1","proposal":{"milestones":[],"proposed_ratchets":[],"summary":"replan"}}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"orchestration_audit_submit","arguments":{
                "run_id":"orch-1",
                "milestone_scope":"ms-1",
                "layer":"spec_conformance",
                "approved":false,
                "summary":"found blocker",
                "findings":[{"severity":"blocker","file":"src/lib.rs","line":9,"rationale":"broken"}],
                "winner_candidate":"c"
            }}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"orchestration_audit_submit","arguments":{
                "run_id":"orch-1",
                "milestone_scope":"ms-1",
                "layer":"deterministic_ratchet",
                "approved":true,
                "summary":"forged L1"
            }}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"orchestration_handoff_get","arguments":{"run_id":"orch-1","generation":2}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"swarm_bus_post","arguments":{"run_id":"orch-1","channel":"audit","kind":"challenge","content":"check edge","mentions":["@all"],"reply_to_seq":1,"requires_ack":true}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"swarm_bus_read","arguments":{"run_id":"orch-1","channel":"audit","since_seq":1,"mention_target":"@all"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"swarm_bus_ack","arguments":{"run_id":"orch-1","seq":4}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"inbox_ack","arguments":{"item_id":"inbox-u1","approved":true}}}),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"swarm_bus_ack","arguments":{"run_id":"orch-1","seq":4,"extra":1}}}),
        ],
    )
    .await;

    assert_eq!(responses[0]["result"]["isError"], false, "{}", responses[0]);
    assert_eq!(responses[1]["result"]["isError"], false, "{}", responses[1]);

    // Domain error: immutable_completed_milestone
    assert_eq!(responses[2]["result"]["isError"], true);
    let err2: Value =
        serde_json::from_str(responses[2]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(err2["code"], "immutable_completed_milestone");

    // Valid audit verdict with arbitrary winner_candidate "c"
    assert_eq!(responses[3]["result"]["isError"], false, "{}", responses[3]);

    // Forged L1 audit verdict -> untrusted_audit_origin
    assert_eq!(responses[4]["result"]["isError"], true);
    let err4: Value =
        serde_json::from_str(responses[4]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(err4["code"], "untrusted_audit_origin");

    assert_eq!(responses[5]["result"]["isError"], false, "{}", responses[5]);
    assert_eq!(responses[6]["result"]["isError"], false, "{}", responses[6]);
    assert_eq!(responses[7]["result"]["isError"], false, "{}", responses[7]);
    assert_eq!(responses[8]["result"]["isError"], false, "{}", responses[8]);

    // inbox_ack forwarded worker_token -> Daemon 403 forbidden_worker_action
    assert_eq!(responses[9]["result"]["isError"], true);
    let err9: Value =
        serde_json::from_str(responses[9]["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap();
    assert_eq!(err9["code"], "forbidden_worker_action");

    // Unknown field rejected
    assert_eq!(responses[10]["error"]["code"], -32602);

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 10);
    for (idx, (_, tok)) in seen.iter().enumerate() {
        assert_eq!(
            tok.as_deref(),
            Some(expected_token.as_str()),
            "request {idx} missing forwarded worker_token on IPC envelope"
        );
    }
    assert_eq!(
        seen[0].0,
        IpcRequest::OrchestrationList {
            project_id: Some("proj-1".into()),
            strategy: Some(OrchestrationStrategyInput::Goal),
            status: Some(OrchestrationRunStatus::Running),
            limit: Some(DEFAULT_LIST_LIMIT),
        }
    );
    assert_eq!(
        seen[1].0,
        IpcRequest::OrchestrationGet {
            run_id: "orch-1".into(),
        }
    );
    assert_eq!(
        seen[2].0,
        IpcRequest::OrchestrationProposePlan {
            run_id: "orch-1".into(),
            proposal: PlanProposal {
                milestones: vec![],
                proposed_ratchets: vec![],
                summary: Some("replan".into()),
            },
        }
    );
    assert!(matches!(
        &seen[3].0,
        IpcRequest::OrchestrationAuditSubmit { winner_candidate, findings, .. }
            if winner_candidate.as_deref() == Some("c") && findings.len() == 1
    ));
    assert_eq!(
        seen[5].0,
        IpcRequest::OrchestrationHandoffGet {
            run_id: "orch-1".into(),
            generation: Some(2),
            handoff_id: None,
        }
    );
    assert_eq!(
        seen[6].0,
        IpcRequest::SwarmBusPost {
            run_id: "orch-1".into(),
            channel: Some("audit".into()),
            kind: SwarmBusKind::Challenge,
            content: "check edge".into(),
            mentions: vec!["@all".into()],
            reply_to_seq: Some(1),
            requires_ack: Some(true),
        }
    );
    assert_eq!(
        seen[7].0,
        IpcRequest::SwarmBusRead {
            run_id: "orch-1".into(),
            channel: Some("audit".into()),
            since_seq: Some(1),
            limit: Some(DEFAULT_LIST_LIMIT),
            mention_target: Some("@all".into()),
        }
    );
    assert_eq!(
        seen[8].0,
        IpcRequest::SwarmBusAck {
            run_id: "orch-1".into(),
            seq: 4,
        }
    );
    assert!(matches!(
        &seen[9].0,
        IpcRequest::InboxResolve { item_id, approved: true, .. } if item_id == "inbox-u1"
    ));

    ipc_task.abort();
}

#[tokio::test]
async fn tool_policy_fails_closed_for_workers_and_preserves_resident_bot_access() {
    let (_sock_dir, sock_paths) = test_paths();
    // Separate directory from socket_path.parent() to simulate Windows named pipes.
    let (_bundle_dir, bundle_paths) = test_paths();

    let (recorded, ipc_task) = spawn_mock_ipc_with_tokens(sock_paths.ipc_socket(), |req, _tok| {
        match req {
            IpcRequest::OrchestrationGet { run_id } => {
                IpcResponse::OrchestrationRun(OrchestrationRunDetail {
                    summary: sample_run_summary(&run_id),
                    constraints: vec![],
                    paused_cursor_json: None,
                    audit_config_version: 1,
                    config: OrchestrationConfig::default(),
                    base_commit_sha: None,
                    best_verified_commit_sha: None,
                    consecutive_plateau_rounds: 0,
                    last_diff_digest: None,
                    external_artifacts_dir: None,
                    milestones: vec![],
                    generations: vec![],
                    latest_handoff: None,
                    audit_verdicts: vec![],
                    proposed_ratchets: vec![],
                    worker_runs: vec![],
                })
            }
            IpcRequest::InboxResolve { item_id, .. } => IpcResponse::ack(item_id),
            IpcRequest::OrchestrationList { .. } => IpcResponse::OrchestrationRuns(vec![]),
            other => IpcResponse::Error {
                code: "unexpected".into(),
                message: format!("{other:?}"),
            },
        }
    })
    .await;

    let assert_forbidden = |resp: &Value, label: &str| {
        assert_eq!(resp["result"]["isError"], true, "{label}: {resp}");
        let body: Value = serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap())
            .expect("json error payload");
        assert_eq!(body["code"], "forbidden_worker_action", "{label}: {body}");
    };

    // 1. Worker with worker_token but missing bundle_hash fails closed.
    let missing_hash_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-1".into()), None)
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_token(Some("t".repeat(64)));
    let r = run_session(
        missing_hash_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_status","arguments":{"run_id":"r1"}}})],
    )
    .await;
    assert_forbidden(&r[0], "worker_token missing bundle_hash");

    // 2. Worker with run_id but missing bundle_hash fails closed.
    let run_id_missing_hash_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-2".into()), None)
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_env(None, Some("wr-2".into()));
    let r = run_session(
        run_id_missing_hash_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}})],
    )
    .await;
    assert_forbidden(&r[0], "run_id missing bundle_hash");

    // 3. Path traversal / uppercase / short bundle_hash fails closed.
    for bad_hash in ["../escape", &"A".repeat(64), "deadbeef"] {
        let bad_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-3".into()), None)
            .with_bundles_dir(Some(bundle_paths.bundles_dir()))
            .with_worker_env(Some(bad_hash.into()), Some("wr-3".into()));
        let r = run_session(
            bad_ctx,
            vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}})],
        )
        .await;
        assert_forbidden(&r[0], bad_hash);
    }

    // 4. Missing bundles_dir or unreadable bundle file fails closed.
    let valid_hash = "d".repeat(64);
    let no_dir_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-4".into()), None)
        .with_worker_env(Some(valid_hash.clone()), Some("wr-4".into()));
    let r = run_session(
        no_dir_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}})],
    )
    .await;
    assert_forbidden(&r[0], "missing bundles_dir");

    let missing_file_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-5".into()), None)
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_env(Some(valid_hash.clone()), Some("wr-5".into()));
    let r = run_session(
        missing_file_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}})],
    )
    .await;
    assert_forbidden(&r[0], "missing bundle json");

    // 5. Mismatched bundle.bundle_hash inside JSON fails closed.
    let tampered_hash = "e".repeat(64);
    write_test_bundle(&bundle_paths.bundles_dir(), &tampered_hash, &["orchestration_list"]);
    let target_tampered = bundle_paths.bundles_dir().join(format!("{valid_hash}.json"));
    std::fs::copy(
        bundle_paths.bundles_dir().join(format!("{tampered_hash}.json")),
        &target_tampered,
    )
    .unwrap();
    let tampered_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-6".into()), None)
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_env(Some(valid_hash), Some("wr-6".into()));
    let r = run_session(
        tampered_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}})],
    )
    .await;
    assert_forbidden(&r[0], "mismatched bundle_hash");

    // All fail-closed checks above must NOT have hit IPC at all.
    assert!(recorded.lock().unwrap().is_empty());

    // 6. Read-only reviewer bundle loaded from distinct bundles_dir blocks inbox_ack/propose_plan,
    //    allows orchestration_status, and forwards worker_token.
    let ro_hash = "f".repeat(64);
    write_test_bundle(
        &bundle_paths.bundles_dir(),
        &ro_hash,
        &[
            "orchestration_status",
            "orchestration_audit_submit",
            "skill_list",
            "skill_read",
        ],
    );
    let ro_tok = "r".repeat(64);
    let ro_ctx = McpContext::new(sock_paths.ipc_socket(), Some("wr-ro".into()), Some("proj-1".into()))
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_env(Some(ro_hash.clone()), Some("wr-ro".into()))
        .with_worker_token(Some(ro_tok.clone()));
    let r = run_session(
        ro_ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inbox_ack","arguments":{"item_id":"i1","approved":true}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"orchestration_propose_plan","arguments":{"run_id":"r1","proposal":{}}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"orchestration_status","arguments":{"run_id":"r1"}}}),
        ],
    )
    .await;
    assert_forbidden(&r[0], "ro reviewer inbox_ack");
    assert_forbidden(&r[1], "ro reviewer propose_plan");
    assert_eq!(r[2]["result"]["isError"], false, "{}", r[2]);

    // 7. Non-worker context with bundle_hash still enforces allowed_swarmoo_tools.
    let pinned_no_worker_ctx = McpContext::new(sock_paths.ipc_socket(), Some("bot-pinned".into()), None)
        .with_bundles_dir(Some(bundle_paths.bundles_dir()))
        .with_worker_env(Some(ro_hash), None);
    let r = run_session(
        pinned_no_worker_ctx,
        vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inbox_ack","arguments":{"item_id":"i1","approved":true}}})],
    )
    .await;
    assert_forbidden(&r[0], "pinned non-worker inbox_ack");

    // 8. Legacy Track-1 resident PTY Bot (no run_id, no worker_token, no bundle_hash) keeps full access.
    let resident_ctx = McpContext::new(sock_paths.ipc_socket(), Some("bot-admin".into()), Some("proj-1".into()));
    let r = run_session(
        resident_ctx,
        vec![
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inbox_ack","arguments":{"item_id":"i-human","approved":true}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"orchestration_list","arguments":{}}}),
        ],
    )
    .await;
    assert_eq!(r[0]["result"]["isError"], false, "{}", r[0]);
    assert_eq!(r[1]["result"]["isError"], false, "{}", r[1]);

    let seen = recorded.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].1.as_deref(), Some(ro_tok.as_str()));
    assert!(matches!(&seen[0].0, IpcRequest::OrchestrationGet { run_id } if run_id == "r1"));
    assert_eq!(seen[1].1, None);
    assert!(matches!(&seen[1].0, IpcRequest::InboxResolve { item_id, .. } if item_id == "i-human"));
    assert_eq!(seen[2].1, None);
    assert!(matches!(&seen[2].0, IpcRequest::OrchestrationList { .. }));

    ipc_task.abort();
}

#[test]
fn from_paths_and_env_loads_bundles_dir_and_worker_token() {
    if std::env::var_os("SWARMOO_MCP_ENV_CHILD").is_some() {
        let (_dir, paths) = test_paths();
        let ctx = McpContext::from_paths_and_env(&paths);
        assert_eq!(ctx.bundles_dir.as_deref(), Some(paths.bundles_dir().as_path()));
        assert_eq!(ctx.worker_token.as_deref(), Some("env-tok-123"));
        assert_eq!(ctx.bundle_hash.as_deref(), Some("0123456789abcdef".repeat(4).as_str()));
        assert_eq!(ctx.run_id.as_deref(), Some("wr-env-1"));
        assert_eq!(ctx.bot_id.as_deref(), Some("wr-env-1"));
        return;
    }

    let status = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .arg("--exact")
        .arg("from_paths_and_env_loads_bundles_dir_and_worker_token")
        .env("SWARMOO_MCP_ENV_CHILD", "1")
        .env("SWARMOO_WORKER_TOKEN", "env-tok-123")
        .env("SWARMOO_BUNDLE_HASH", "0123456789abcdef".repeat(4))
        .env("SWARMOO_RUN_ID", "wr-env-1")
        .env_remove("SWARMOO_BOT_ID")
        .status()
        .expect("spawn child test");
    assert!(status.success(), "child env test failed: {status}");
}
