use std::path::PathBuf;
use std::time::Duration;

use swarmoo_core::{
    BotSpawnSpec, BotState, ChatMessage, ConfigPatch, EngineKind, InboxCategory, InboxNew,
    InboxScope, IpcClient, IpcEvent, IpcFrame, IpcListener, IpcRequest, IpcResponse, JrpgTheme,
    Locale, MAX_IPC_FRAME_BYTES, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN, PaseoMode,
    PowCommandResult, PowEvidence, ProjectSpec, SafetyMode, TaskSpec, TaskStatus, read_frame,
    write_frame,
};

#[test]
fn every_ipc_request_response_and_event_variant_round_trips_json() {
    let requests = vec![
        IpcRequest::Ping,
        IpcRequest::DaemonStop,
        IpcRequest::GetSnapshot,
        IpcRequest::ConfigGet,
        IpcRequest::ConfigUpdate(ConfigPatch {
            locale: Some(Locale::Zh),
            ..Default::default()
        }),
        IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("p1".into()),
            name: "demo".into(),
            primary_repo_path: PathBuf::from("/repo"),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Classroom,
            template_source: None,
            config_json: None,
        }),
        IpcRequest::BotSpawn(BotSpawnSpec {
            id: None,
            project_id: "p1".into(),
            nickname: Some("Bob".into()),
            avatar_id: None,
            engine: EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: Some("t1".into()),
            branch: Some("feat/t1".into()),
        }),
        IpcRequest::BotTeardown {
            bot_id: "b1".into(),
        },
        IpcRequest::BotHookReport {
            bot_id: "b1".into(),
            state_hint: BotState::WaitingHuman,
        },
        IpcRequest::PtyAttach {
            bot_id: "b1".into(),
            cols: 120,
            rows: 40,
        },
        IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: vec![0x03],
        },
        IpcRequest::PtyResize {
            bot_id: "b1".into(),
            cols: 100,
            rows: 30,
        },
        IpcRequest::ChatPost {
            project_id: "p1".into(),
            channel_id: "main".into(),
            sender_id: "human".into(),
            content: "hi".into(),
        },
        IpcRequest::ChatList {
            project_id: "p1".into(),
            channel_id: "main".into(),
            limit: 50,
        },
        IpcRequest::InboxSend(InboxNew {
            scope: InboxScope::User,
            target_bot_id: None,
            project_id: Some("p1".into()),
            category: InboxCategory::Approval,
            payload_json: "{}".into(),
            pow_evidence_json: None,
            priority: PRIORITY_ADMIN,
        }),
        IpcRequest::InboxList {
            scope: "user".into(),
            project_id: Some("p1".into()),
            bot_id: None,
        },
        IpcRequest::InboxResolve {
            item_id: "i1".into(),
            approved: true,
            note: Some("ok".into()),
        },
        IpcRequest::BbGet {
            namespace: "project:p1".into(),
            key: "k1".into(),
        },
        IpcRequest::BbCasSet {
            namespace: "project:p1".into(),
            key: "k1".into(),
            expected_version: 1,
            value_json: "{}".into(),
            updated_by: "b1".into(),
        },
        IpcRequest::BbSearch {
            project_id: "p1".into(),
            query: "foo:bar".into(),
            tier: Some("warm".into()),
            limit: 10,
        },
        IpcRequest::TaskUpsert(TaskSpec {
            id: None,
            project_id: "p1".into(),
            swarm_id: None,
            title: "t".into(),
            deps: vec![],
            assignee_bot_id: None,
            reviewer_bot_id: None,
            branch: None,
            status: Some(TaskStatus::InProgress),
        }),
        IpcRequest::PaseoStart {
            project_id: "p1".into(),
            mode: PaseoMode::LeadSidekick,
            goal: "ship".into(),
        },
        IpcRequest::TaskSubmitPow {
            task_id: "t1".into(),
            pow: PowEvidence {
                commands: vec![PowCommandResult {
                    command: "cargo test".into(),
                    exit_code: 0,
                    summary: "passed".into(),
                }],
                diff_stat: "1 file".into(),
                notes: None,
            },
        },
        IpcRequest::ShimCheck {
            bot_id: "b1".into(),
            program: "git".into(),
            args: vec!["push".into()],
            cwd: PathBuf::from("/wt"),
        },
        IpcRequest::QuotaProbeNow,
        IpcRequest::SleepytokenTick {
            project_id: "p1".into(),
        },
        IpcRequest::PromptList,
        IpcRequest::PromptSave {
            role: "worker".into(),
            content: "# worker".into(),
        },
        IpcRequest::PromptReset {
            role: "worker".into(),
        },
        IpcRequest::PromptExportZip {
            dest: PathBuf::from("/tmp/prompts.zip"),
        },
        IpcRequest::PromptImportZip {
            src: PathBuf::from("/tmp/prompts.zip"),
        },
        IpcRequest::PromptRollback {
            backup_name: "prompts-20261226.zip".into(),
        },
        IpcRequest::TemplateExport {
            project_id: "p1".into(),
            dest: PathBuf::from("/tmp/tpl.zip"),
        },
        IpcRequest::TemplateImport {
            src: PathBuf::from("/tmp/tpl.zip"),
            repo_path: PathBuf::from("/repo"),
        },
        IpcRequest::RemoteToggle {
            enabled: true,
            password: Some("pw".into()),
        },
    ];
    for req in requests {
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<IpcRequest>(&json).unwrap(), req);
    }

    let responses = vec![
        IpcResponse::ack("ok"),
        IpcResponse::CasConflict {
            current_version: 7,
            current_value_json: r#"{"v":7}"#.into(),
        },
        IpcResponse::ShimVerdict {
            allow: false,
            extra_args: vec!["-c".into(), "core.fsmonitor=false".into()],
            reason: Some("needs approval".into()),
        },
        IpcResponse::Error {
            code: "not_found".into(),
            message: "missing".into(),
        },
    ];
    for resp in responses {
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(serde_json::from_str::<IpcResponse>(&json).unwrap(), resp);
    }

    let events = vec![
        IpcEvent::PtySnapshot {
            bot_id: "b1".into(),
            cols: 80,
            rows: 24,
            vt_replay: b"\x1b[32mhi\x1b[0m".to_vec(),
        },
        IpcEvent::PtyOutput {
            bot_id: "b1".into(),
            seq: 42,
            data: b"ok\r\n".to_vec(),
        },
        IpcEvent::BotStateChanged {
            bot_id: "b1".into(),
            state: BotState::Coding,
        },
        IpcEvent::InboxUpdated {
            item_id: "i1".into(),
            scope: "user".into(),
        },
        IpcEvent::ChatMessageAdded(ChatMessage {
            id: "m1".into(),
            project_id: "p1".into(),
            channel_id: "main".into(),
            sender_bot_id: "human".into(),
            priority: PRIORITY_HUMAN,
            content: "go".into(),
            created_at: 1,
        }),
    ];
    for ev in events {
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<IpcEvent>(&json).unwrap(), ev);
    }
}

#[tokio::test]
async fn unix_listener_sets_0600_mode_and_streams_length_prefixed_frames() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("daemon.sock");
    let listener = IpcListener::bind(&sock).await.unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket mode must be 0600, got {mode:o}");
    }

    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let req: IpcFrame = read_frame(&mut stream).await.unwrap().unwrap();
        assert_eq!(
            req,
            IpcFrame::Request {
                id: 1,
                req: IpcRequest::Ping,
            }
        );
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id: 1,
                resp: IpcResponse::ack("pong"),
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut stream,
            &IpcFrame::Event(IpcEvent::BotStateChanged {
                bot_id: "b1".into(),
                state: BotState::Running,
            }),
        )
        .await
        .unwrap();
    });

    let mut session = swarmoo_core::IpcSession::connect(&sock).await.unwrap();
    let resp = session.request(IpcRequest::Ping).await.unwrap();
    assert_eq!(resp, IpcResponse::ack("pong"));
    let second = session.recv_event().await.unwrap();
    assert_eq!(
        second,
        IpcEvent::BotStateChanged {
            bot_id: "b1".into(),
            state: BotState::Running,
        }
    );
    assert!(session.recv_event().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn ipc_session_rejects_post_disconnect_requests_and_never_deadlocks_under_event_burst() {
    // 1. Post-EOF request must fail immediately instead of hanging forever.
    let dir = tempfile::tempdir().unwrap();
    let sock_eof = dir.path().join("eof.sock");
    let listener = IpcListener::bind(&sock_eof).await.unwrap();
    let server_eof = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        drop(stream);
    });
    let mut session = swarmoo_core::IpcSession::connect(&sock_eof).await.unwrap();
    server_eof.await.unwrap();
    // Wait until reader observes EOF.
    assert!(session.recv_event().await.is_none());
    let err = tokio::time::timeout(
        Duration::from_secs(1),
        session.request(IpcRequest::Ping),
    )
    .await
    .expect("post-disconnect request must not hang")
    .expect_err("post-disconnect request must return error");
    assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);

    // 2. Single-task consumer must not deadlock when >512 events arrive ahead of a Response.
    let sock_burst = dir.path().join("burst.sock");
    let listener = IpcListener::bind(&sock_burst).await.unwrap();
    let server_burst = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let req = read_frame::<_, IpcFrame>(&mut stream).await.unwrap().unwrap();
        let id = match req {
            IpcFrame::Request { id, .. } => id,
            other => panic!("unexpected frame: {other:?}"),
        };
        for seq in 0..600u64 {
            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::PtyOutput {
                    bot_id: "b1".into(),
                    seq,
                    data: b"x".to_vec(),
                }),
            )
            .await
            .unwrap();
        }
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id,
                resp: IpcResponse::ack("after-burst"),
            },
        )
        .await
        .unwrap();
    });
    let mut session = swarmoo_core::IpcSession::connect(&sock_burst).await.unwrap();
    let resp = tokio::time::timeout(
        Duration::from_secs(2),
        session.request(IpcRequest::Ping),
    )
    .await
    .expect("event burst must not deadlock response delivery")
    .unwrap();
    assert_eq!(resp, IpcResponse::ack("after-burst"));
    let mut received = 0;
    while let Some(ev) = session.recv_event().await {
        if matches!(ev, IpcEvent::PtyOutput { .. }) {
            received += 1;
        }
    }
    assert_eq!(received, 600);
    server_burst.await.unwrap();

    // 3. Dropping IpcSession/handle immediately closes the socket & aborts reader (no FD/task leak).
    let sock_drop = dir.path().join("drop.sock");
    let listener = IpcListener::bind(&sock_drop).await.unwrap();
    let server_drop = tokio::spawn(async move {
        let mut stream = listener.accept().await.unwrap();
        let eof = tokio::time::timeout(
            Duration::from_secs(1),
            read_frame::<_, IpcFrame>(&mut stream),
        )
        .await
        .expect("server must observe EOF promptly when client drops IpcSessionHandle")
        .unwrap();
        assert!(eof.is_none());
    });
    let session = swarmoo_core::IpcSession::connect(&sock_drop).await.unwrap();
    let (handle, mut event_rx) = session.split();
    drop(handle);
    let ev = tokio::time::timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .expect("event_rx must close promptly when handle drops");
    assert!(ev.is_none());
    server_drop.await.unwrap();
}

#[tokio::test]
async fn read_frame_rejects_oversized_and_truncated_payloads() {
    let oversized = ((MAX_IPC_FRAME_BYTES as u32) + 1).to_be_bytes();
    let mut cursor = std::io::Cursor::new(oversized.to_vec());
    let err = read_frame::<_, IpcRequest>(&mut cursor).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let mut truncated = std::io::Cursor::new(vec![0, 0, 0, 10, b'{', b'"']);
    let err = read_frame::<_, IpcRequest>(&mut truncated).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn test_spawned_ipc_target() {
    let Ok(sock) = std::env::var("SWARMOO_TEST_IPC_SERVER_SOCK") else {
        return;
    };
    let listener = IpcListener::bind(std::path::Path::new(&sock))
        .await
        .unwrap();
    let mut stream = listener.accept().await.unwrap();
    if let Some(IpcFrame::Request {
        id,
        req: IpcRequest::Ping,
    }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
    {
        write_frame(
            &mut stream,
            &IpcFrame::Response {
                id,
                resp: IpcResponse::ack("spawned"),
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn connect_or_spawn_launches_target_when_no_listener_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("auto.sock");
    let exe = std::env::current_exe().unwrap();
    let sock_str = sock.to_string_lossy().into_owned();

    let mut stream = IpcClient::connect_or_spawn_with(
        &sock,
        &exe,
        &["--exact", "test_spawned_ipc_target"],
        &[("SWARMOO_TEST_IPC_SERVER_SOCK", sock_str.as_str())],
        Duration::from_secs(5),
    )
    .await
    .unwrap();

    let resp = IpcClient::send_request(&mut stream, &IpcRequest::Ping)
        .await
        .unwrap();
    assert_eq!(resp, IpcResponse::ack("spawned"));
}
