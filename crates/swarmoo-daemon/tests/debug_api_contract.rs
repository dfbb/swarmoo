use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use swarmoo_core::{AuditLayer, BotState, IpcClient, IpcEvent, IpcRequest, SwarmooPaths};
use swarmoo_daemon::{
    DaemonCore, DaemonDeps, DaemonHarness, DaemonOptions, DebugApiConfig, run_server_loop,
};
use swarmoo_pty::PtyOutputMsg;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct HttpResp {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl HttpResp {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", self.text()))
    }
}

async fn http_req(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    auth_bearer: Option<&str>,
    body: Option<Value>,
) -> HttpResp {
    http_req_with_worker_token(addr, method, path_and_query, auth_bearer, None, body).await
}

async fn http_req_with_worker_token(
    addr: SocketAddr,
    method: Method,
    path_and_query: &str,
    auth_bearer: Option<&str>,
    worker_token: Option<&str>,
    body: Option<Value>,
) -> HttpResp {
    let stream = TcpStream::connect(addr)
        .await
        .expect("connect debug api");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(header::HOST, addr.to_string());
    if let Some(tok) = auth_bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(wtok) = worker_token {
        builder = builder.header("X-Swarmoo-Worker-Token", wtok);
    }
    let payload = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Bytes::from(serde_json::to_vec(&v).unwrap())
        }
        None => Bytes::new(),
    };
    let req = builder.body(Full::new(payload)).unwrap();
    let resp = sender.send_request(req).await.expect("send request");
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    HttpResp {
        status,
        headers,
        body,
    }
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
        &["add", "."][..],
        &["commit", "-m", "init"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

async fn create_project(addr: SocketAddr, id: &str, name: &str, repo: &Path) -> Value {
    let resp = http_req(
        addr,
        Method::POST,
        "/api/v1/projects",
        None,
        Some(json!({
            "id": id,
            "name": name,
            "primary_repo_path": repo,
            "jrpg_theme": "office",
            "safety_mode": "tiered"
        })),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    resp.json()
}

async fn create_project_with_admin(addr: SocketAddr, id: &str, name: &str, repo: &Path) -> Value {
    let resp = http_req(
        addr,
        Method::POST,
        "/api/v1/projects",
        None,
        Some(json!({
            "id": id,
            "name": name,
            "primary_repo_path": repo,
            "jrpg_theme": "office",
            "safety_mode": "tiered",
            "spawn_admin": true
        })),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    resp.json()
}

#[tokio::test]
async fn discovery_health_snapshot_ipc_and_events_sse() {
    let dir = TempDir::new().unwrap();
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    let doc = http_req(addr, Method::GET, "/api.md", None, None).await;
    assert_eq!(doc.status, StatusCode::OK);
    assert!(
        doc.headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("text/markdown"))
    );
    assert!(doc.text().contains("Swarmoo Local Web Debug API"));

    let health = http_req(addr, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(health.status, StatusCode::OK);
    let hj = health.json();
    assert_eq!(hj["ok"], true);
    assert_eq!(hj["debug_api_port"], addr.port());
    assert!(hj["pid"].as_u64().unwrap() > 0);

    let snap = http_req(addr, Method::GET, "/api/v1/snapshot", None, None).await;
    assert_eq!(snap.status, StatusCode::OK);
    let sj = snap.json();
    assert!(sj["projects"].is_array());
    assert!(sj["bots"].is_array());

    let ipc = http_req(
        addr,
        Method::POST,
        "/api/v1/ipc",
        None,
        Some(serde_json::to_value(IpcRequest::Ping).unwrap()),
    )
    .await;
    assert_eq!(ipc.status, StatusCode::OK);
    assert_eq!(ipc.json()["Ack"]["message"], "pong");

    let mut sse = TcpStream::connect(addr).await.unwrap();
    sse.write_all(
        format!(
            "GET /api/v1/events/stream HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    harness.core().emit_event(IpcEvent::BotStateChanged {
        bot_id: "bot-sse".into(),
        state: BotState::Thinking,
    });

    let polled = http_req(addr, Method::GET, "/api/v1/events?since=0&limit=10", None, None).await;
    assert_eq!(polled.status, StatusCode::OK);
    let pj = polled.json();
    assert!(pj["latest_seq"].as_u64().unwrap() >= 1);
    assert!(
        pj["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["event"]["BotStateChanged"]["bot_id"] == "bot-sse")
    );

    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(2), sse.read(&mut buf))
        .await
        .expect("sse timed out")
        .expect("sse read");
    let mut full = String::from_utf8_lossy(&buf[..n]).into_owned();
    if !full.contains("bot-sse") {
        let n2 = tokio::time::timeout(Duration::from_secs(2), sse.read(&mut buf))
            .await
            .expect("sse event timed out")
            .expect("sse read 2");
        full.push_str(&String::from_utf8_lossy(&buf[..n2]));
    }
    assert!(full.contains("text/event-stream"), "sse headers: {full}");
    assert!(full.contains("bot-sse"), "sse payload: {full}");

    let miss = http_req(addr, Method::GET, "/api/v1/nope", None, None).await;
    assert_eq!(miss.status, StatusCode::NOT_FOUND);
    assert_eq!(miss.json()["error"]["code"], "not_found");

    // Verify ring buffer caps at 512 records with monotonic seq.
    for i in 0..520 {
        harness.core().emit_event(IpcEvent::BotStateChanged {
            bot_id: format!("ring-{i}"),
            state: BotState::Idle,
        });
    }
    let ring = http_req(addr, Method::GET, "/api/v1/events?since=0&limit=512", None, None).await;
    assert_eq!(ring.status, StatusCode::OK);
    let rj = ring.json();
    let events = rj["events"].as_array().unwrap();
    assert_eq!(events.len(), 512);
    let latest = rj["latest_seq"].as_u64().unwrap();
    assert!(latest >= 521);
    assert_eq!(events.last().unwrap()["seq"].as_u64().unwrap(), latest);
    assert_eq!(events.first().unwrap()["seq"].as_u64().unwrap(), latest - 511);

    harness.shutdown().await;
}

#[tokio::test]
async fn projects_and_templates_roundtrip() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo-a");
    let imported_repo = dir.path().join("repo-b");
    let tpl_zip = dir.path().join("proj-template.zip");
    init_git_repo(&repo);
    init_git_repo(&imported_repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    let created = create_project(addr, "proj-alpha", "Alpha", &repo).await;
    assert_eq!(created["id"], "proj-alpha");

    let list = http_req(addr, Method::GET, "/api/v1/projects", None, None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(
        list.json()
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "proj-alpha")
    );

    let export = http_req(
        addr,
        Method::POST,
        "/api/v1/projects/proj-alpha/template/export",
        None,
        Some(json!({ "dest": tpl_zip })),
    )
    .await;
    assert_eq!(export.status, StatusCode::OK, "{}", export.text());
    assert!(tpl_zip.exists());

    let import = http_req(
        addr,
        Method::POST,
        "/api/v1/templates/import",
        None,
        Some(json!({ "src": tpl_zip, "repo_path": imported_repo })),
    )
    .await;
    assert_eq!(import.status, StatusCode::OK, "{}", import.text());
    let imported_id = import.json()["id"].as_str().unwrap().to_string();
    assert_ne!(imported_id, "proj-alpha");

    let del = http_req(
        addr,
        Method::DELETE,
        "/api/v1/projects/proj-alpha",
        None,
        None,
    )
    .await;
    assert_eq!(del.status, StatusCode::OK, "{}", del.text());

    let list_after = http_req(addr, Method::GET, "/api/v1/projects", None, None).await;
    let projects = list_after.json();
    assert!(
        !projects
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "proj-alpha")
    );
    assert!(
        projects
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == imported_id)
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn bots_terminal_input_resize_wait_and_lifecycle() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-bot", "BotProj", &repo).await;

    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-bot",
            "nickname": "Alice",
            "engine": "codex",
            "role": "worker",
            "model_slot": "coder",
            "mcp_enabled": true,
            "bare_profile": false
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    // Omitting model_slot / bare_profile applies role defaults across Planner / Worker / Reviewer.
    let planner_spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-bot",
            "nickname": "Plan",
            "engine": "claude_code",
            "role": "planner"
        })),
    )
    .await;
    assert_eq!(planner_spawn.status, StatusCode::OK, "{}", planner_spawn.text());
    let pj = planner_spawn.json();
    assert_eq!(pj["role"], "planner");
    assert_eq!(pj["model_slot"], "planner");
    assert_eq!(pj["bare_profile"], false);
    assert!(pj["worktree_path"].is_null());

    let default_worker = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-bot",
            "nickname": "DefaultW",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(default_worker.status, StatusCode::OK, "{}", default_worker.text());
    let dwj = default_worker.json();
    assert_eq!(dwj["model_slot"], "coder");
    assert_eq!(dwj["bare_profile"], true);

    let default_reviewer = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-bot",
            "nickname": "DefaultR",
            "engine": "agy",
            "role": "reviewer"
        })),
    )
    .await;
    assert_eq!(default_reviewer.status, StatusCode::OK, "{}", default_reviewer.text());
    let drj = default_reviewer.json();
    assert_eq!(drj["model_slot"], "reviewer");
    assert_eq!(drj["bare_profile"], true);
    assert!(drj["worktree_path"].is_null());

    let list = http_req(
        addr,
        Method::GET,
        "/api/v1/bots?project_id=proj-bot",
        None,
        None,
    )
    .await;
    assert_eq!(list.status, StatusCode::OK);
    assert!(
        list.json()
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"] == bot_id && b["nickname"] == "Alice")
    );

    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(b"line-one\r\nREADY> prompt\r\n".to_vec()),
    );

    // Terminal formats: json, text, lines, ansi.
    let term_json = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=json&tail=20"),
        None,
        None,
    )
    .await;
    assert_eq!(term_json.status, StatusCode::OK);
    let tj = term_json.json();
    assert_eq!(tj["bot_id"], bot_id);
    assert_eq!(tj["nickname"], "Alice");
    assert_eq!(tj["engine"], "codex");
    assert_eq!(tj["running"], true);
    assert!(tj["screen"].as_str().unwrap().contains("READY> prompt"));
    assert!(tj["ansi_replay"].as_str().unwrap().contains("READY> prompt"));
    assert!(tj["cols"].as_u64().unwrap() > 0);
    assert!(tj["rows"].as_u64().unwrap() > 0);

    let term_text = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=text&tail=20"),
        None,
        None,
    )
    .await;
    assert_eq!(term_text.status, StatusCode::OK);
    assert!(term_text.text().contains("line-one"));
    assert!(term_text.text().contains("READY> prompt"));

    let term_lines = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=lines&tail=20"),
        None,
        None,
    )
    .await;
    assert_eq!(term_lines.status, StatusCode::OK);
    assert!(
        term_lines.json()["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l.as_str().unwrap().contains("READY> prompt"))
    );

    let term_ansi = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=ansi&tail=20"),
        None,
        None,
    )
    .await;
    assert_eq!(term_ansi.status, StatusCode::OK);
    assert!(term_ansi.text().contains("\x1b[2J"));

    // Input: raw_base64 + text + enter + keys.
    let raw = base64::engine::general_purpose::STANDARD.encode(b"RAW:");
    let input_resp = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/input"),
        None,
        Some(json!({
            "raw_base64": raw,
            "text": "hello world",
            "enter": true,
            "keys": ["Down", "Ctrl+C"]
        })),
    )
    .await;
    assert_eq!(input_resp.status, StatusCode::OK, "{}", input_resp.text());
    let sent = harness.pty().sent_bytes(&bot_id);
    assert!(sent.starts_with(b"RAW:hello world"), "sent={sent:?}");
    assert!(sent.contains(&b'\r'), "sent={sent:?}");
    assert!(sent.contains(&0x03), "expected Ctrl+C byte in sent={sent:?}");

    let bad_key = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/input"),
        None,
        Some(json!({ "keys": ["NotARealKey"] })),
    )
    .await;
    assert_eq!(bad_key.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_key.json()["error"]["code"], "unknown_key");

    let bad_b64 = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/input"),
        None,
        Some(json!({ "raw_base64": "!!!not-base64!!!" })),
    )
    .await;
    assert_eq!(bad_b64.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_b64.json()["error"]["code"], "invalid_base64");

    // Resize updates terminal dimensions and PTY size.
    let resize = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/resize"),
        None,
        Some(json!({ "cols": 100, "rows": 28 })),
    )
    .await;
    assert_eq!(resize.status, StatusCode::OK, "{}", resize.text());
    let resized = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=json"),
        None,
        None,
    )
    .await;
    assert_eq!(resized.json()["cols"], 100);
    assert_eq!(resized.json()["rows"], 28);
    assert_eq!(harness.pty().last_size(&bot_id), Some((100, 28)));

    // Wait matches existing text immediately.
    let wait_ok = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/wait"),
        None,
        Some(json!({
            "contains_text": "READY> prompt",
            "not_contains_text": "ERROR_BOOM",
            "timeout_ms": 1000,
            "poll_ms": 50
        })),
    )
    .await;
    assert_eq!(wait_ok.status, StatusCode::OK);
    assert_eq!(wait_ok.json()["matched"], true);

    // Wait times out cleanly when text never arrives.
    let wait_miss = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/wait"),
        None,
        Some(json!({
            "contains_text": "NEVER_APPEARS",
            "timeout_ms": 150,
            "poll_ms": 50
        })),
    )
    .await;
    assert_eq!(wait_miss.status, StatusCode::OK);
    assert_eq!(wait_miss.json()["matched"], false);

    // Teardown -> running: false terminal view + 409 on input.
    let teardown = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/teardown"),
        None,
        None,
    )
    .await;
    assert_eq!(teardown.status, StatusCode::OK, "{}", teardown.text());
    let stopped_view = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=json"),
        None,
        None,
    )
    .await;
    assert_eq!(stopped_view.status, StatusCode::OK);
    assert_eq!(stopped_view.json()["running"], false);

    let stopped_input = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/input"),
        None,
        Some(json!({ "text": "ping" })),
    )
    .await;
    assert_eq!(stopped_input.status, StatusCode::CONFLICT);
    assert_eq!(stopped_input.json()["error"]["code"], "session_stopped");

    // Restart -> running: true again.
    let restart = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/restart"),
        None,
        None,
    )
    .await;
    assert_eq!(restart.status, StatusCode::OK, "{}", restart.text());
    let restarted_view = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal?format=json"),
        None,
        None,
    )
    .await;
    assert_eq!(restarted_view.json()["running"], true);

    // Delete -> terminal returns 404.
    let del = http_req(
        addr,
        Method::DELETE,
        &format!("/api/v1/bots/{bot_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(del.status, StatusCode::OK, "{}", del.text());
    let gone = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/bots/{bot_id}/terminal"),
        None,
        None,
    )
    .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    harness.shutdown().await;
}

#[tokio::test]
async fn chat_inbox_tasks_and_blackboard_routes() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-collab", "Collab", &repo).await;

    // Chat
    let missing_pid = http_req(addr, Method::GET, "/api/v1/chat", None, None).await;
    assert_eq!(missing_pid.status, StatusCode::BAD_REQUEST);

    let chat_post = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-collab",
            "content": "hello swarm"
        })),
    )
    .await;
    assert_eq!(chat_post.status, StatusCode::OK, "{}", chat_post.text());
    let msg_id = chat_post.json()["id"].as_str().unwrap().to_string();

    let chat_list = http_req(
        addr,
        Method::GET,
        "/api/v1/chat?project_id=proj-collab&channel_id=main&limit=10",
        None,
        None,
    )
    .await;
    assert_eq!(chat_list.status, StatusCode::OK);
    assert!(
        chat_list
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == msg_id && m["content"] == "hello swarm")
    );

    // Inbox
    let inbox_post = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "user",
            "project_id": "proj-collab",
            "category": "approval",
            "payload_json": "{\"action\":\"deploy\"}",
            "priority": 50
        })),
    )
    .await;
    assert_eq!(inbox_post.status, StatusCode::OK, "{}", inbox_post.text());
    let item_id = inbox_post.json()["id"].as_str().unwrap().to_string();

    let inbox_list = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=proj-collab",
        None,
        None,
    )
    .await;
    assert_eq!(inbox_list.status, StatusCode::OK);
    assert!(
        inbox_list
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == item_id)
    );

    let inbox_resolve = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{item_id}/resolve"),
        None,
        Some(json!({ "approved": true, "note": "ok" })),
    )
    .await;
    assert_eq!(inbox_resolve.status, StatusCode::OK, "{}", inbox_resolve.text());
    assert_eq!(inbox_resolve.json()["status"], "approved");

    // Tasks, PoW & Review
    let task_post = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "project_id": "proj-collab",
            "title": "Build editor",
            "status": "pending",
            "deps": []
        })),
    )
    .await;
    assert_eq!(task_post.status, StatusCode::OK, "{}", task_post.text());
    let task_id = task_post.json()["id"].as_str().unwrap().to_string();

    let task_list = http_req(
        addr,
        Method::GET,
        "/api/v1/tasks?project_id=proj-collab",
        None,
        None,
    )
    .await;
    assert_eq!(task_list.status, StatusCode::OK);
    assert!(
        task_list
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == task_id)
    );

    let pow = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/pow"),
        None,
        Some(json!({
            "commands": [{ "command": "cargo test", "exit_code": 0, "summary": "ok" }],
            "diff_stat": "1 file changed",
            "notes": "done"
        })),
    )
    .await;
    assert_eq!(pow.status, StatusCode::OK, "{}", pow.text());
    // Track-2 headless tasks (assignee_bot_id = null) record PoW metadata without bypassing Ratcheting.
    assert_eq!(pow.json()["status"], "pending");
    assert!(pow.json()["pow_evidence_json"].is_string());

    let ready = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": task_id,
            "project_id": "proj-collab",
            "title": "Build editor",
            "status": "ready_for_review",
            "deps": []
        })),
    )
    .await;
    assert_eq!(ready.status, StatusCode::OK, "{}", ready.text());

    let review_no_evidence = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({
            "summary": "needs docs",
            "findings": [{ "severity": "blocker", "rationale": "needs docs" }]
        })),
    )
    .await;
    assert_eq!(review_no_evidence.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        review_no_evidence.json()["error"]["code"],
        "invalid_blocker_finding"
    );

    let review_reject = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({
            "summary": "needs docs",
            "findings": [{
                "severity": "blocker",
                "file": "src/lib.rs",
                "line": 1,
                "rationale": "needs docs"
            }]
        })),
    )
    .await;
    assert_eq!(review_reject.status, StatusCode::OK, "{}", review_reject.text());
    assert_eq!(review_reject.json()["status"], "rework");

    let ready_again = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": task_id,
            "project_id": "proj-collab",
            "title": "Build editor",
            "status": "ready_for_review",
            "deps": []
        })),
    )
    .await;
    assert_eq!(ready_again.status, StatusCode::OK, "{}", ready_again.text());

    let review_approve = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({
            "summary": "lgtm",
            "findings": [{ "severity": "nit", "rationale": "nice cleanup" }]
        })),
    )
    .await;
    assert_eq!(review_approve.status, StatusCode::OK, "{}", review_approve.text());
    assert_eq!(review_approve.json()["status"], "done");

    // Blackboard CAS set + conflict + get + list + search
    let bb_set = http_req(
        addr,
        Method::POST,
        "/api/v1/blackboard/set",
        None,
        Some(json!({
            "namespace": "project:proj-collab",
            "key": "architecture",
            "expected_version": 0,
            "value_json": "{\"stack\":\"SwiftPM+AppKit\"}",
            "updated_by": "human"
        })),
    )
    .await;
    assert_eq!(bb_set.status, StatusCode::OK, "{}", bb_set.text());
    assert_eq!(bb_set.json()["version"], 1);

    let bb_conflict = http_req(
        addr,
        Method::POST,
        "/api/v1/blackboard/set",
        None,
        Some(json!({
            "namespace": "project:proj-collab",
            "key": "architecture",
            "expected_version": 0,
            "value_json": "{\"stack\":\"stale\"}"
        })),
    )
    .await;
    assert_eq!(bb_conflict.status, StatusCode::CONFLICT);
    let cj = bb_conflict.json();
    assert_eq!(cj["error"]["code"], "cas_conflict");
    assert_eq!(cj["error"]["current_version"], 1);

    let bb_get = http_req(
        addr,
        Method::GET,
        "/api/v1/blackboard/get?namespace=project:proj-collab&key=architecture",
        None,
        None,
    )
    .await;
    assert_eq!(bb_get.status, StatusCode::OK);
    assert_eq!(bb_get.json()["version"], 1);

    let bb_list = http_req(
        addr,
        Method::GET,
        "/api/v1/blackboard?namespace=project:proj-collab",
        None,
        None,
    )
    .await;
    assert_eq!(bb_list.status, StatusCode::OK);
    assert!(
        bb_list
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"] == "architecture")
    );

    let bb_search = http_req(
        addr,
        Method::GET,
        "/api/v1/blackboard/search?project_id=proj-collab&q=SwiftPM&limit=10",
        None,
        None,
    )
    .await;
    assert_eq!(bb_search.status, StatusCode::OK, "{}", bb_search.text());
    assert!(bb_search.json().is_array());

    harness.shutdown().await;
}

#[tokio::test]
async fn config_llm_prompts_quota_sleepytoken_and_remote_routes() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    let prompts_zip = dir.path().join("prompts.zip");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-cfg", "Cfg", &repo).await;

    let cfg_get = http_req(addr, Method::GET, "/api/v1/config", None, None).await;
    assert_eq!(cfg_get.status, StatusCode::OK);

    let cfg_set = http_req(
        addr,
        Method::POST,
        "/api/v1/config",
        None,
        Some(json!({ "locale": "zh", "reserve_percent": 15.0 })),
    )
    .await;
    assert_eq!(cfg_set.status, StatusCode::OK, "{}", cfg_set.text());
    assert_eq!(cfg_set.json()["locale"], "zh");

    // Unconfigured custom_llm_api -> 400 bad_request without leaking secrets.
    let llm = http_req(
        addr,
        Method::POST,
        "/api/v1/llm/test",
        None,
        Some(json!({ "prompt": "Reply OK" })),
    )
    .await;
    assert_eq!(llm.status, StatusCode::BAD_REQUEST, "{}", llm.text());
    assert_eq!(llm.json()["error"]["code"], "bad_request");

    // Legacy /api/v1/prompts* routes are deleted outright (404 Not Found).
    let old_prompts = http_req(addr, Method::GET, "/api/v1/prompts", None, None).await;
    assert_eq!(old_prompts.status, StatusCode::NOT_FOUND);
    let old_admin_prompt = http_req(addr, Method::GET, "/api/v1/prompts/admin", None, None).await;
    assert_eq!(old_admin_prompt.status, StatusCode::NOT_FOUND);

    // Unified Capability Library: list, filter, get, save v1/v2, versions, rollback v3, delete override.
    let cap_list = http_req(addr, Method::GET, "/api/v1/capabilities?kind=skill&q=blocker", None, None).await;
    assert_eq!(cap_list.status, StatusCode::OK, "{}", cap_list.text());
    let filtered = cap_list.json();
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    assert_eq!(filtered[0]["id"], "adversarial-review");

    let get_worker = http_req(addr, Method::GET, "/api/v1/capabilities/prompt/worker", None, None).await;
    assert_eq!(get_worker.status, StatusCode::OK, "{}", get_worker.text());
    assert_eq!(get_worker.json()["asset"]["layer"], "builtin");

    let save_v1 = http_req(
        addr,
        Method::PUT,
        "/api/v1/capabilities/prompt/worker",
        None,
        Some(json!({
            "layer": "global",
            "content": "---\nrole: worker\nmodel_slot: coder\n---\n# Worker V1\n",
            "note": "v1"
        })),
    )
    .await;
    assert_eq!(save_v1.status, StatusCode::OK, "{}", save_v1.text());
    assert_eq!(save_v1.json()["asset"]["version"], 1);

    let save_v2 = http_req(
        addr,
        Method::PUT,
        "/api/v1/capabilities/prompt/worker",
        None,
        Some(json!({
            "layer": "global",
            "content": "---\nrole: worker\nmodel_slot: coder\n---\n# Worker V2\n",
            "note": "v2"
        })),
    )
    .await;
    assert_eq!(save_v2.status, StatusCode::OK, "{}", save_v2.text());
    assert_eq!(save_v2.json()["asset"]["version"], 2);

    let vers = http_req(
        addr,
        Method::GET,
        "/api/v1/capabilities/prompt/worker/versions?layer=global",
        None,
        None,
    )
    .await;
    assert_eq!(vers.status, StatusCode::OK, "{}", vers.text());
    assert_eq!(vers.json().as_array().unwrap().len(), 2);

    let rollback = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/prompt/worker/rollback",
        None,
        Some(json!({ "layer": "global", "target_version": 1 })),
    )
    .await;
    assert_eq!(rollback.status, StatusCode::OK, "{}", rollback.text());
    assert_eq!(rollback.json()["asset"]["version"], 3);

    let pin_v2 = http_req(
        addr,
        Method::GET,
        "/api/v1/capabilities/prompt/worker?version=2",
        None,
        None,
    )
    .await;
    assert_eq!(pin_v2.status, StatusCode::OK);
    assert!(pin_v2.json()["asset"]["stripped_body"].as_str().unwrap().contains("Worker V2"));

    // Import real 3rd/orca-flow skill, trust scripts, read on demand, check telemetry & preview.
    let orca_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../3rd/orca-flow");
    let imported = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/skills/import",
        None,
        Some(json!({ "src_dir": orca_dir, "layer": "global" })),
    )
    .await;
    assert_eq!(imported.status, StatusCode::OK, "{}", imported.text());
    assert_eq!(imported.json()["asset"]["id"], "orca-flow");
    assert!(imported.json()["scripts_tree_sha256"].is_string());

    let trust = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/skills/orca-flow/trust",
        None,
        Some(json!({ "layer": "global", "trusted": true })),
    )
    .await;
    assert_eq!(trust.status, StatusCode::OK, "{}", trust.text());

    let skill_read = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/skills/orca-flow/read",
        None,
        Some(json!({ "subpath": "references/worker-rules.md", "caller_id": "test-run" })),
    )
    .await;
    assert_eq!(skill_read.status, StatusCode::OK, "{}", skill_read.text());
    assert!(skill_read.json()["content"].as_str().unwrap().contains("Worker"));

    let bind = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/bindings",
        None,
        Some(json!({
            "id": "b-proj-cfg",
            "project_id": "proj-cfg",
            "scope": { "scope_kind": "project", "scope_id": "proj-cfg" },
            "prompt_override": null,
            "prompt_version": { "kind": "latest" },
            "scenarios": ["feature-standard"],
            "skill_ops": [],
            "updated_at": 1
        })),
    )
    .await;
    assert_eq!(bind.status, StatusCode::OK, "{}", bind.text());

    let bind_list = http_req(
        addr,
        Method::GET,
        "/api/v1/capabilities/bindings?project_id=proj-cfg",
        None,
        None,
    )
    .await;
    assert_eq!(bind_list.status, StatusCode::OK);
    assert!(bind_list.json().as_array().unwrap().iter().any(|b| b["id"] == "b-proj-cfg"));

    let preview = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/preview",
        None,
        Some(json!({ "project_id": "proj-cfg", "role": "worker" })),
    )
    .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    assert_eq!(preview.json()["budget_tokens"], 2500);
    assert!(!preview.json()["hot_context_md"].as_str().unwrap().starts_with("---"));

    let del_bind = http_req(
        addr,
        Method::DELETE,
        "/api/v1/capabilities/bindings/b-proj-cfg",
        None,
        None,
    )
    .await;
    assert_eq!(del_bind.status, StatusCode::OK);

    let del_override = http_req(
        addr,
        Method::DELETE,
        "/api/v1/capabilities/prompt/worker?layer=global",
        None,
        None,
    )
    .await;
    assert_eq!(del_override.status, StatusCode::OK);
    let _ = prompts_zip;

    // Quota, Sleepytoken & Remote
    let quota_get = http_req(addr, Method::GET, "/api/v1/quota", None, None).await;
    assert_eq!(quota_get.status, StatusCode::OK);

    let quota_probe = http_req(addr, Method::POST, "/api/v1/quota/probe", None, None).await;
    assert_eq!(quota_probe.status, StatusCode::OK, "{}", quota_probe.text());

    let st_tick = http_req(
        addr,
        Method::POST,
        "/api/v1/sleepytoken/tick",
        None,
        Some(json!({ "project_id": "proj-cfg" })),
    )
    .await;
    assert_eq!(st_tick.status, StatusCode::OK, "{}", st_tick.text());
    assert!(st_tick.json().get("ran").is_some());

    let remote_off = http_req(
        addr,
        Method::POST,
        "/api/v1/remote/toggle",
        None,
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(remote_off.status, StatusCode::OK, "{}", remote_off.text());
    assert_eq!(remote_off.json()["enabled"], false);

    harness.shutdown().await;
}

#[tokio::test]
async fn cors_disabled_by_default_and_enabled_when_configured() {
    let dir1 = TempDir::new().unwrap();
    let (h1, addr1) =
        DaemonHarness::start_with_debug_api(dir1.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    let r1 = http_req(addr1, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(r1.status, StatusCode::OK);
    assert!(r1.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

    let opt1 = http_req(addr1, Method::OPTIONS, "/api/v1/health", None, None).await;
    assert_eq!(opt1.status, StatusCode::NO_CONTENT);
    assert!(opt1.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    h1.shutdown().await;

    let dir2 = TempDir::new().unwrap();
    let (h2, addr2) = DaemonHarness::start_with_debug_api(
        dir2.path().to_path_buf(),
        DebugApiConfig {
            port: 0,
            allow_cors: true,
            bearer_token: None,
        },
    )
    .await;

    let r2 = http_req(addr2, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(r2.status, StatusCode::OK);
    assert_eq!(
        r2.headers
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );

    let opt2 = http_req(addr2, Method::OPTIONS, "/api/v1/health", None, None).await;
    assert_eq!(opt2.status, StatusCode::NO_CONTENT);
    assert_eq!(
        opt2.headers
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    h2.shutdown().await;
}

#[tokio::test]
async fn bearer_token_guards_api_and_sse_while_api_md_stays_public() {
    let dir = TempDir::new().unwrap();
    let (harness, addr) = DaemonHarness::start_with_debug_api(
        dir.path().to_path_buf(),
        DebugApiConfig {
            port: 0,
            allow_cors: false,
            bearer_token: Some("secret-tok".into()),
        },
    )
    .await;

    let doc = http_req(addr, Method::GET, "/api.md", None, None).await;
    assert_eq!(doc.status, StatusCode::OK);

    let unauth = http_req(addr, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(unauth.status, StatusCode::UNAUTHORIZED);

    let wrong = http_req(addr, Method::GET, "/api/v1/health", Some("wrong"), None).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);

    let ok = http_req(addr, Method::GET, "/api/v1/health", Some("secret-tok"), None).await;
    assert_eq!(ok.status, StatusCode::OK);

    // SSE rejects unauthenticated request cleanly (and Content-Length matches body exactly).
    let mut sse = TcpStream::connect(addr).await.unwrap();
    sse.write_all(
        format!("GET /api/v1/events/stream HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), sse.read_to_end(&mut raw))
        .await
        .expect("sse 401 should close cleanly")
        .expect("read_to_end");
    let text = String::from_utf8_lossy(&raw);
    assert!(text.starts_with("HTTP/1.1 401 Unauthorized"), "got: {text}");
    let (_, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(
        text.contains(&format!("Content-Length: {}", body.len())),
        "mismatched content-length in: {text}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn server_loop_writes_and_cleans_debug_api_port_file() {
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let dir = TempDir::new().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().to_path_buf());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let deps = DaemonDeps {
        options: DaemonOptions {
            submit_delay: Duration::ZERO,
            enable_os_inhibit: false,
            debug_api: DebugApiConfig {
                port,
                allow_cors: false,
                bearer_token: None,
            },
            ..Default::default()
        },
        remote_bind_addr: Some("127.0.0.1:0".into()),
        ..Default::default()
    };
    let core = DaemonCore::init(paths.clone(), deps, shutdown_tx)
        .await
        .unwrap();
    let server_task = tokio::spawn(run_server_loop(Arc::clone(&core), shutdown_rx));

    let port_file = paths.home().join("debug-api.port");
    let mut ready = false;
    for _ in 0..40 {
        if port_file.exists() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ready, "debug-api.port was not created");
    let recorded = std::fs::read_to_string(&port_file).unwrap();
    assert_eq!(recorded.trim(), port.to_string());

    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let health = http_req(addr, Method::GET, "/api/v1/health", None, None).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.json()["debug_api_port"], port);

    let stop = IpcClient::request(&paths.ipc_socket(), &IpcRequest::DaemonStop)
        .await
        .unwrap();
    assert!(stop.is_ok());
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server_loop timed out")
        .expect("server_loop panicked")
        .expect("server_loop error");
    assert!(!port_file.exists(), "debug-api.port should be removed on shutdown");
}

#[tokio::test]
async fn worker_auto_worktree_pow_review_merges_branch_and_waiting_human_escalates_inbox() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-wt", "WorktreeFlow", &repo).await;

    // 1. Spawning a Worker without explicit worktree_slug auto-allocates an isolated git worktree.
    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-wt",
            "nickname": "Alice",
            "engine": "codex",
            "role": "worker",
            "model_slot": "coder",
            "mcp_enabled": true
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let sj = spawn.json();
    let bot_id = sj["id"].as_str().unwrap().to_string();
    let wt_path = Path::new(
        sj["worktree_path"]
            .as_str()
            .expect("worker must auto-allocate git worktree"),
    )
    .to_path_buf();
    assert!(wt_path.exists());
    assert_ne!(wt_path, repo);

    // 2. Bracketed-paste input reports total sent_bytes across all chunks and wraps paste.
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[?2004h".to_vec()));
    let inp = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/input"),
        None,
        Some(json!({
            "text": "hello",
            "enter": true,
            "keys": ["Down", "Enter"]
        })),
    )
    .await;
    assert_eq!(inp.status, StatusCode::OK, "{}", inp.text());
    // \x1b[200~ (6) + hello (5) + \x1b[201~ (6) + \r (1) + Down (3) + Enter (1) = 22 bytes
    assert!(
        inp.json()["sent_bytes"].as_u64().unwrap() >= 20,
        "sent_bytes must accumulate all writes: {}",
        inp.text()
    );
    let sent = harness.pty().sent_bytes(&bot_id);
    assert!(
        sent.windows(6).any(|w| w == b"\x1b[200~"),
        "bracketed paste start missing: {sent:?}"
    );

    // 3. WaitingHuman screen output escalates a Global User Inbox approval item.
    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(
            b"Trust this folder?\r\n> 1. Trust and continue\r\nenter continue \xc2\xb7 esc back\r\n"
                .to_vec(),
        ),
    );
    let mut found_cli_approval = false;
    for _ in 0..30 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-wt",
            None,
            None,
        )
        .await;
        if inbox
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["category"] == "approval" && i["payload_json"].as_str().unwrap().contains("cli_prompt"))
        {
            found_cli_approval = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(found_cli_approval, "WaitingHuman must surface in Global User Inbox");

    // Leaving WaitingHuman back to Idle auto-resolves pending cli_prompt Inbox items.
    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(b"\x1b[2J\x1b[H\xe2\x80\xba Ask Codex to do anything\r\n? for shortcuts\r\n".to_vec()),
    );
    let mut cleared = false;
    for _ in 0..30 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-wt",
            None,
            None,
        )
        .await;
        let still_pending = inbox
            .json()
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["status"] == "pending" && i["payload_json"].as_str().unwrap().contains("cli_prompt"));
        if !still_pending {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(cleared, "cli_prompt Inbox item must auto-resolve when bot leaves WaitingHuman");

    // Teardown (which removes worktree on disk) followed by Restart recreates the worktree cleanly.
    let td = http_req(addr, Method::POST, &format!("/api/v1/bots/{bot_id}/teardown"), None, None).await;
    assert_eq!(td.status, StatusCode::OK, "{}", td.text());
    assert!(!wt_path.exists(), "teardown removes worktree");
    let rs = http_req(addr, Method::POST, &format!("/api/v1/bots/{bot_id}/restart"), None, None).await;
    assert_eq!(rs.status, StatusCode::OK, "{}", rs.text());
    assert!(wt_path.is_dir(), "restart must recreate missing worktree dir");

    // 4. Worker commits a file in its worktree, submits PoW, and approved review merges into main.
    std::fs::write(wt_path.join("src/note.rs"), "pub fn note() -> &'static str { \"ok\" }\n")
        .unwrap();
    for args in [
        &["add", "src/note.rs"][..],
        &["commit", "-m", "feat: add note module"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(&wt_path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    let task = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "project_id": "proj-wt",
            "title": "Add note module",
            "assignee_bot_id": bot_id,
            "reviewer_bot_id": "admin-proj-wt",
            "status": "in_progress"
        })),
    )
    .await;
    assert_eq!(task.status, StatusCode::OK, "{}", task.text());
    let task_id = task.json()["id"].as_str().unwrap().to_string();

    let pow = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/pow"),
        None,
        Some(json!({
            "commands": [{ "command": "cargo test", "exit_code": 0, "summary": "1 passed" }],
            "diff_stat": "src/note.rs | 1 +"
        })),
    )
    .await;
    assert_eq!(pow.status, StatusCode::OK, "{}", pow.text());
    assert_eq!(pow.json()["status"], "ratcheting");

    let ready = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": task_id,
            "project_id": "proj-wt",
            "title": "Add note module",
            "assignee_bot_id": bot_id,
            "status": "ready_for_review"
        })),
    )
    .await;
    assert_eq!(ready.status, StatusCode::OK, "{}", ready.text());

    let review = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({ "summary": "clean merge", "findings": [] })),
    )
    .await;
    assert_eq!(review.status, StatusCode::OK, "{}", review.text());
    assert_eq!(review.json()["status"], "done");
    assert!(repo.join("src/note.rs").is_file(), "completed task branch must merge into primary repo");
    assert!(wt_path.join("src/note.rs").is_file(), "resident Track-1 bot worktree must stay intact");

    harness.shutdown().await;
}

#[tokio::test]
async fn resolve_inbox_forwards_cli_prompt_approval_and_cancel_without_double_send() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-prompt", "PromptProj", &repo).await;

    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-prompt",
            "nickname": "CodexWait",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    // 1. Trigger a [y/n] prompt and approve via Global User Inbox.
    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(b"Run command? [y/n]\r\n".to_vec()),
    );
    let mut item_id = None;
    for _ in 0..40 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-prompt",
            None,
            None,
        )
        .await;
        if let Some(id) = inbox.json().as_array().unwrap().iter().find_map(|i| {
            let p: Value = serde_json::from_str(i["payload_json"].as_str()?).ok()?;
            (i["status"] == "pending" && p["kind"] == "cli_prompt" && p["bot_id"] == bot_id)
                .then(|| i["id"].as_str().unwrap().to_string())
        }) {
            item_id = Some(id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let approve_id = item_id.expect("expected pending cli_prompt inbox item");
    let before_approve = harness.pty().sent_bytes(&bot_id).len();

    let resolved = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{approve_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(resolved.status, StatusCode::OK, "{}", resolved.text());
    assert_eq!(&harness.pty().sent_bytes(&bot_id)[before_approve..], b"y\r");

    // Re-resolving an already resolved item must not send duplicate keystrokes.
    let len_after_first = harness.pty().sent_bytes(&bot_id).len();
    let second = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{approve_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.text());
    assert_eq!(harness.pty().sent_bytes(&bot_id).len(), len_after_first);

    // 2. Rejecting a selector prompt sends Escape.
    harness.pty().emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[Hok\r\n".to_vec()));
    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(b"Trust this folder?\r\n> Yes\r\n  No\r\n".to_vec()),
    );
    let mut reject_id = None;
    for _ in 0..40 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-prompt",
            None,
            None,
        )
        .await;
        if let Some(id) = inbox.json().as_array().unwrap().iter().find_map(|i| {
            let p: Value = serde_json::from_str(i["payload_json"].as_str()?).ok()?;
            (i["status"] == "pending" && p["kind"] == "cli_prompt" && p["bot_id"] == bot_id)
                .then(|| i["id"].as_str().unwrap().to_string())
        }) {
            reject_id = Some(id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let reject_item_id = reject_id.expect("expected second pending cli_prompt inbox item");
    let before_reject = harness.pty().sent_bytes(&bot_id).len();
    let rejected = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{reject_item_id}/resolve"),
        None,
        Some(json!({ "approved": false })),
    )
    .await;
    assert_eq!(rejected.status, StatusCode::OK, "{}", rejected.text());
    assert_eq!(&harness.pty().sent_bytes(&bot_id)[before_reject..], b"\x1b");

    // 3. Approving when selector cursor rests on `No` sends Down + Enter (`\x1b[B\r`).
    let no_item = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "user",
            "target_bot_id": bot_id,
            "project_id": "proj-prompt",
            "category": "approval",
            "payload_json": serde_json::to_string(&json!({
                "bot_id": bot_id,
                "kind": "cli_prompt",
                "screen_tail": "Trust this folder?\n  Yes\n❯ No"
            })).unwrap(),
            "priority": 100
        })),
    )
    .await;
    assert_eq!(no_item.status, StatusCode::OK, "{}", no_item.text());
    let no_item_id = no_item.json()["id"].as_str().unwrap().to_string();
    let before_down = harness.pty().sent_bytes(&bot_id).len();
    let approved_no = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{no_item_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(approved_no.status, StatusCode::OK, "{}", approved_no.text());
    assert_eq!(&harness.pty().sent_bytes(&bot_id)[before_down..], b"\x1b[B\r");

    harness.shutdown().await;
}

#[tokio::test]
async fn wait_chat_after_id_derives_project_and_never_false_matches_unknown_id() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-wait", "WaitProj", &repo).await;

    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-wait",
            "nickname": "WaitBot",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    let first = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({ "project_id": "proj-wait", "content": "first message" })),
    )
    .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let first_id = first.json()["id"].as_str().unwrap().to_string();

    // Unknown chat_after_id (without project_id) must NOT false-match pre-existing history.
    let miss = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/wait"),
        None,
        Some(json!({
            "chat_after_id": "msg-does-not-exist",
            "timeout_ms": 150,
            "poll_ms": 50
        })),
    )
    .await;
    assert_eq!(miss.status, StatusCode::OK, "{}", miss.text());
    assert_eq!(miss.json()["matched"], false);
    assert_eq!(miss.json()["new_chat_messages"].as_array().unwrap().len(), 0);

    // Known chat_after_id (still omitting project_id) matches strictly newer messages.
    let second = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({ "project_id": "proj-wait", "content": "second reply" })),
    )
    .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.text());
    let second_id = second.json()["id"].as_str().unwrap().to_string();

    let hit = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/bots/{bot_id}/wait"),
        None,
        Some(json!({
            "chat_after_id": first_id,
            "timeout_ms": 500,
            "poll_ms": 50
        })),
    )
    .await;
    assert_eq!(hit.status, StatusCode::OK, "{}", hit.text());
    let hj = hit.json();
    assert_eq!(hj["matched"], true);
    let msgs = hj["new_chat_messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["id"], second_id);

    harness.shutdown().await;
}

#[tokio::test]
async fn config_round_trips_effort_and_engine_models() {
    let dir = TempDir::new().unwrap();
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    let patched = http_req(
        addr,
        Method::POST,
        "/api/v1/config",
        None,
        Some(json!({
            "model_tiering": {
                "planner": {
                    "model": "",
                    "allow_flagship": true,
                    "effort": "low",
                    "engine_models": { "claude_code": "claude-haiku-4-5" }
                },
                "coder": {
                    "model": "",
                    "allow_flagship": true,
                    "effort": "low",
                    "engine_models": {
                        "codex": "gpt-5-mini",
                        "agy": "gemini-3.1-flash-lite"
                    }
                },
                "reviewer": {
                    "model": "",
                    "allow_flagship": true,
                    "effort": "low",
                    "engine_models": {}
                },
                "automation_summarizer": {
                    "model": "",
                    "allow_flagship": false,
                    "effort": "low",
                    "engine_models": {}
                }
            }
        })),
    )
    .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    let body = patched.json();
    assert_eq!(body["model_tiering"]["planner"]["effort"], "low");
    assert_eq!(
        body["model_tiering"]["coder"]["engine_models"]["agy"],
        "gemini-3.1-flash-lite"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn divider_heavy_and_chained_waiting_human_prompts_preserve_selector_and_emit_fresh_inbox() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-chain", "ChainProj", &repo).await;
    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-chain",
            "nickname": "ClaudeChain",
            "engine": "claude_code",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    let divider = "─".repeat(135);
    let prompt1 = format!(
        "{divider}\r\nAuto mode couldn't check this action\r\n{divider}\r\n{divider}\r\n{divider}\r\n{divider}\r\n❯ No\r\n  Yes\r\n"
    );
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(prompt1.into_bytes()));

    let mut first_id = None;
    for _ in 0..40 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-chain",
            None,
            None,
        )
        .await;
        if let Some(item) = inbox.json().as_array().unwrap().iter().find(|i| {
            let p: Value = serde_json::from_str(i["payload_json"].as_str().unwrap_or("{}")).unwrap_or_default();
            i["status"] == "pending" && p["kind"] == "cli_prompt" && p["bot_id"] == bot_id
        }) {
            let p: Value = serde_json::from_str(item["payload_json"].as_str().unwrap()).unwrap();
            assert!(
                p["screen_tail"].as_str().unwrap().contains("❯ No"),
                "divider lines must not truncate selector: {p}"
            );
            first_id = Some(item["id"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let first_id = first_id.expect("expected first cli_prompt inbox item");
    let before = harness.pty().sent_bytes(&bot_id).len();
    let approved = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{first_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text());
    assert_eq!(
        &harness.pty().sent_bytes(&bot_id)[before..],
        b"\x1b[B\r",
        "approving prompt with selector on No must send Down + Enter"
    );

    // Emit a second prompt WITHOUT leaving WaitingHuman (chained prompt case).
    harness.pty().emit_output(
        &bot_id,
        PtyOutputMsg::Data(
            b"\x1b[2J\x1b[HFile access: hot_context.md\r\nDo you want to proceed?\r\n> Yes\r\n  No\r\n"
                .to_vec(),
        ),
    );
    let mut second_id = None;
    for _ in 0..40 {
        let inbox = http_req(
            addr,
            Method::GET,
            "/api/v1/inbox?scope=user&project_id=proj-chain",
            None,
            None,
        )
        .await;
        if let Some(id) = inbox.json().as_array().unwrap().iter().find_map(|i| {
            let p: Value = serde_json::from_str(i["payload_json"].as_str()?).ok()?;
            (i["status"] == "pending"
                && p["kind"] == "cli_prompt"
                && p["bot_id"] == bot_id
                && p["screen_tail"].as_str().unwrap_or("").contains("hot_context.md"))
                .then(|| i["id"].as_str().unwrap().to_string())
        }) {
            second_id = Some(id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        second_id.is_some(),
        "chained WaitingHuman prompt must emit a fresh pending cli_prompt inbox item"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn ansi_spinner_redraws_do_not_trigger_rotation_and_waiting_human_deduplicates_redraws() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-dedup", "DedupProj", &repo).await;
    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-dedup",
            "nickname": "CodexDedup",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    // 1. Heavy ANSI/CSI/CR spinner redraw spam must NOT trigger premature context rotation.
    let spinner_frame = "\r\x1b[2K⠋ Working (12s · esc to interrupt) — thinking...\x1b[?2026h\x1b[?2026l";
    let spam = spinner_frame.repeat(5_000);
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(spam.into_bytes()));
    harness.tick().await;
    assert_eq!(
        harness.pty().kills(&bot_id),
        0,
        "ANSI spinner redraw frames must not trigger context rotation"
    );

    // 2. Multiple redraw frames of one WaitingHuman modal emit exactly ONE pending cli_prompt item.
    for i in 0..5 {
        let frame = format!(
            "\x1b[2J\x1b[HAllow command? ({i}s)\r\n> Yes\r\n  No\r\n"
        );
        harness
            .pty()
            .emit_output(&bot_id, PtyOutputMsg::Data(frame.into_bytes()));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    let inbox = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=proj-dedup",
        None,
        None,
    )
    .await;
    let pending_prompts: Vec<_> = inbox
        .json()
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| {
            let p: Value =
                serde_json::from_str(i["payload_json"].as_str().unwrap_or("{}")).unwrap_or_default();
            i["status"] == "pending" && p["kind"] == "cli_prompt" && p["bot_id"] == bot_id
        })
        .cloned()
        .collect();
    assert_eq!(
        pending_prompts.len(),
        1,
        "modal redraw frames must deduplicate to 1 pending cli_prompt item: {pending_prompts:?}"
    );

    // 3. Deliverable wakeup sent to bot inbox includes #main completion reply hint.
    let resolve = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{}/resolve", pending_prompts[0]["id"].as_str().unwrap()),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(resolve.status, StatusCode::OK, "{}", resolve.text());
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[H? for shortcuts\r\n".to_vec()));
    tokio::time::sleep(Duration::from_millis(30)).await;
    let before_deliv = harness.pty().sent_bytes(&bot_id).len();
    let deliv = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": bot_id,
            "project_id": "proj-dedup",
            "category": "deliverable",
            "payload_json": "{\"task\":\"t1\"}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(deliv.status, StatusCode::OK, "{}", deliv.text());
    harness.tick().await;
    let wake_bytes = String::from_utf8_lossy(&harness.pty().sent_bytes(&bot_id)[before_deliv..]).to_string();
    assert!(
        wake_bytes.contains("[Inbox Deliverable id=inb-") && wake_bytes.contains("\"task\":\"t1\""),
        "deliverable wakeup missing expected payload: {wake_bytes}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn send_inbox_resolves_project_local_nickname_wakes_done_bot_and_uses_real_mcp_capability() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-nick", "NickProj", &repo).await;
    let agy_spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-nick",
            "nickname": "Allen",
            "engine": "agy",
            "role": "worker",
            "mcp_enabled": true
        })),
    )
    .await;
    assert_eq!(agy_spawn.status, StatusCode::OK, "{}", agy_spawn.text());
    let agy_id = agy_spawn.json()["id"].as_str().unwrap().to_string();

    // Stop the AGY bot (Exited(0) -> Done).
    harness.pty().emit_output(
        &agy_id,
        PtyOutputMsg::Exited(swarmoo_pty::PtyExitStatus {
            code: 0,
            signal: None,
        }),
    );
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Address by case-insensitive project-local nickname "allen": must resolve canonical bot_id
    // AND wake the Done bot automatically.
    let inbox = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": "allen",
            "project_id": "proj-nick",
            "category": "deliverable",
            "payload_json": "{\"msg\":\"wake\"}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(inbox.status, StatusCode::OK, "{}", inbox.text());
    assert_eq!(inbox.json()["target_bot_id"], agy_id);

    // Tick dispatches the wakeup; AGY has effective_mcp=false so hints must NOT tell it to call MCP chat_post.
    harness.tick().await;
    let sent = String::from_utf8_lossy(&harness.pty().sent_bytes(&agy_id)).to_string();
    assert!(sent.contains("wake"), "expected Done bot to wake and receive inbox item: {sent}");
    assert!(
        !sent.contains("MCP chat_post"),
        "AGY (effective_mcp=false) must not receive misleading MCP chat_post hint: {sent}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn context_rotation_tracks_ansi_scrollback_and_short_alt_screen_turn_completion() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let harness = DaemonHarness::start_with_options(
        dir.path().to_path_buf(),
        Arc::new(swarmoo_quota::OsProbeEnv),
        Arc::new(swarmoo_tunnel::DefaultTunnelBackend),
        swarmoo_daemon::DaemonOptions {
            submit_delay: Duration::ZERO,
            enable_os_inhibit: false,
            context_budget_tokens: 400,
            debug_api: DebugApiConfig::disabled(),
            ..Default::default()
        },
    )
    .await;
    match harness
        .request(IpcRequest::ProjectUpsert(swarmoo_core::ProjectSpec {
            id: Some("proj-rot".into()),
            name: "RotProj".into(),
            primary_repo_path: repo,
            readonly_repos: vec![],
            safety_mode: swarmoo_core::SafetyMode::Tiered,
            jrpg_theme: swarmoo_core::JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        swarmoo_core::IpcResponse::Project(_) => {}
        other => panic!("unexpected project response: {other:?}"),
    }
    let bot_id = match harness
        .request(IpcRequest::BotSpawn(swarmoo_core::BotSpawnSpec {
            id: None,
            project_id: "proj-rot".into(),
            nickname: Some("AnsiRot".into()),
            avatar_id: None,
            engine: swarmoo_core::EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Worker,
            model_slot: swarmoo_core::ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        swarmoo_core::IpcResponse::Bot(b) => b.id,
        other => panic!("unexpected bot response: {other:?}"),
    };

    // ANSI-styled lines scrolling off row 0 MUST accumulate semantic tokens and trigger rotation at >=60%.
    let mut chunk = String::new();
    for i in 0..80 {
        chunk.push_str(&format!("\x1b[32msemantic output line {i:02}\x1b[0m\r\n"));
    }
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(chunk.into_bytes()));
    harness.tick().await;
    assert!(
        harness.pty().kills(&bot_id) >= 1,
        "ANSI-styled scrolled output must trigger context rotation"
    );

    // Alt-screen short turn completion (Active -> Idle) accumulates tokens once without looping.
    let bot2 = match harness
        .request(IpcRequest::BotSpawn(swarmoo_core::BotSpawnSpec {
            id: None,
            project_id: "proj-rot".into(),
            nickname: Some("AltRot".into()),
            avatar_id: None,
            engine: swarmoo_core::EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Worker,
            model_slot: swarmoo_core::ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        swarmoo_core::IpcResponse::Bot(b) => b.id,
        other => panic!("unexpected bot2 response: {other:?}"),
    };
    let active_alt = format!("\x1b[?1049h\x1b[H{}\r\nesc to interrupt", "z".repeat(1200));
    harness
        .pty()
        .emit_output(&bot2, PtyOutputMsg::Data(active_alt.into_bytes()));
    // While actively working, rotation must wait.
    harness.tick().await;
    assert_eq!(harness.pty().kills(&bot2), 0);
    // Transitioning Active -> Idle settles active-screen chars once and rotates on tick.
    harness
        .pty()
        .emit_output(&bot2, PtyOutputMsg::Data(b"\x1b[2J\x1b[H".to_vec()));
    let done_alt = format!("{}\r\nshift+tab to cycle", "z".repeat(1200));
    harness
        .pty()
        .emit_output(&bot2, PtyOutputMsg::Data(done_alt.into_bytes()));
    harness.tick().await;
    assert!(
        harness.pty().kills(&bot2) >= 1,
        "alt-screen Active -> Idle transition must account active-screen tokens once and rotate"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn bot_inbox_requires_valid_target_supports_project_wide_listing_and_gates_cold_boot() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-p2", "P2Proj", &repo).await;

    // 1. Fail-fast validation on scope=bot without target_bot_id (400) or ghost target (404).
    let missing = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "project_id": "proj-p2",
            "category": "request",
            "payload_json": "{\"x\":1}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST, "{}", missing.text());
    assert_eq!(missing.json()["error"]["code"], "invalid_input");

    let ghost = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": "no-such-bot",
            "project_id": "proj-p2",
            "category": "request",
            "payload_json": "{\"x\":1}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(ghost.status, StatusCode::NOT_FOUND, "{}", ghost.text());
    assert_eq!(ghost.json()["error"]["code"], "not_found");

    // Invalid inbox scope returns 400.
    let bad_scope = http_req(addr, Method::GET, "/api/v1/inbox?scope=bogus", None, None).await;
    assert_eq!(bad_scope.status, StatusCode::BAD_REQUEST, "{}", bad_scope.text());

    // 2. Enable cold-boot gate on ScriptedPtyBackend: wake must wait for idle_prompt before delivery.
    harness.pty().set_cold_boot(true);
    let spawn = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-p2",
            "nickname": "Cody",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await;
    assert_eq!(spawn.status, StatusCode::OK, "{}", spawn.text());
    let bot_id = spawn.json()["id"].as_str().unwrap().to_string();

    let sent = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": "cody",
            "project_id": "proj-p2",
            "category": "request",
            "payload_json": "{\"msg\":\"boot-gated\"}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    assert_eq!(sent.json()["target_bot_id"], bot_id);

    // Unrecognized booting text keeps wake queued.
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"Starting Codex...".to_vec()));
    harness.tick().await;
    assert!(
        harness.pty().sent_bytes(&bot_id).is_empty(),
        "cold-boot gate must hold wake until idle_prompt appears"
    );

    // Project-wide bot inbox query without bot_id AND with nickname both return the item.
    let wide = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=bot&project_id=proj-p2",
        None,
        None,
    )
    .await;
    assert_eq!(wide.status, StatusCode::OK, "{}", wide.text());
    assert_eq!(wide.json().as_array().unwrap().len(), 1);
    let by_nick = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=bot&project_id=proj-p2&bot_id=cody",
        None,
        None,
    )
    .await;
    assert_eq!(by_nick.json().as_array().unwrap().len(), 1);

    // Once Codex prints `context 0% used`, boot_ready flips and tick delivers immediately.
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\r\ncontext 0% used\r\n".to_vec()));
    harness.tick().await;
    let delivered = String::from_utf8_lossy(&harness.pty().sent_bytes(&bot_id)).to_string();
    assert!(delivered.contains("boot-gated"), "expected delivery after idle_prompt: {delivered}");

    // 3. Cold-boot timeout fallback delivers even when a CLI never prints a matched prompt.
    let h_to = DaemonHarness::start_with_options(
        dir.path().join("timeout-home"),
        Arc::new(swarmoo_quota::OsProbeEnv),
        Arc::new(swarmoo_tunnel::DefaultTunnelBackend),
        swarmoo_daemon::DaemonOptions {
            submit_delay: Duration::ZERO,
            enable_os_inhibit: false,
            boot_ready_timeout: Duration::from_millis(60),
            debug_api: DebugApiConfig::disabled(),
            ..Default::default()
        },
    )
    .await;
    h_to.pty().set_cold_boot(true);
    let _ = h_to
        .request(IpcRequest::ProjectUpsert(swarmoo_core::ProjectSpec {
            id: Some("p-to".into()),
            name: "TO".into(),
            primary_repo_path: repo,
            readonly_repos: vec![],
            safety_mode: swarmoo_core::SafetyMode::Tiered,
            jrpg_theme: swarmoo_core::JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await;
    let b_to = match h_to
        .request(IpcRequest::BotSpawn(swarmoo_core::BotSpawnSpec {
            id: None,
            project_id: "p-to".into(),
            nickname: Some("WeirdCli".into()),
            avatar_id: None,
            engine: swarmoo_core::EngineKind::ClaudeCode,
            role: swarmoo_core::BotRole::Worker,
            model_slot: swarmoo_core::ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await
    {
        swarmoo_core::IpcResponse::Bot(b) => b.id,
        other => panic!("unexpected bot: {other:?}"),
    };
    let _ = h_to
        .request(IpcRequest::InboxSend(swarmoo_core::InboxNew {
            scope: swarmoo_core::InboxScope::Bot,
            target_bot_id: Some(b_to.clone()),
            project_id: Some("p-to".into()),
            sender_bot_id: None,
            category: swarmoo_core::InboxCategory::Request,
            payload_json: "{\"msg\":\"after-timeout\"}".into(),
            pow_evidence_json: None,
            priority: 10,
        }))
        .await;
    h_to.tick().await;
    assert!(h_to.pty().sent_bytes(&b_to).is_empty());
    tokio::time::sleep(Duration::from_millis(80)).await;
    h_to.tick().await;
    let timed_out = String::from_utf8_lossy(&h_to.pty().sent_bytes(&b_to)).to_string();
    assert!(timed_out.contains("after-timeout"), "fallback timeout must deliver: {timed_out}");

    h_to.shutdown().await;
    harness.shutdown().await;
}

#[tokio::test]
async fn submit_task_pow_reuses_heterogeneous_reviewer_and_approval_wakes_admin() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project_with_admin(addr, "proj-rev", "RevProj", &repo).await;

    let _admin_id = http_req(addr, Method::GET, "/api/v1/bots?project_id=proj-rev", None, None)
        .await
        .json()
        .as_array()
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let worker_id = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-rev",
            "nickname": "Worker",
            "engine": "codex",
            "role": "worker"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Pre-spawn a single heterogeneous Reviewer (Claude) for the project.
    let _rev_id = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-rev",
            "nickname": "SharedRev",
            "engine": "claude_code",
            "role": "reviewer"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let task_id = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "project_id": "proj-rev",
            "title": "Check reuse",
            "assignee_bot_id": worker_id,
            "status": "in_progress"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let pow = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/pow"),
        None,
        Some(json!({
            "commands": [{ "command": "true", "exit_code": 0, "summary": "ok" }],
            "diff_stat": "1 file"
        })),
    )
    .await;
    assert_eq!(pow.status, StatusCode::OK, "{}", pow.text());
    assert_eq!(pow.json()["status"], "ratcheting", "Track-1 PoW must transition into ratcheting");

    let ready = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": task_id,
            "project_id": "proj-rev",
            "title": "Check reuse",
            "assignee_bot_id": worker_id,
            "status": "ready_for_review"
        })),
    )
    .await;
    assert_eq!(ready.status, StatusCode::OK, "{}", ready.text());

    let bots_after = http_req(addr, Method::GET, "/api/v1/bots?project_id=proj-rev", None, None)
        .await
        .json()
        .as_array()
        .unwrap()
        .len();
    assert_eq!(bots_after, 3, "must not spawn duplicate Reviewer");

    let approved = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({ "summary": "lgtm", "findings": [] })),
    )
    .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.text());
    assert_eq!(approved.json()["status"], "done");

    harness.shutdown().await;
}

#[tokio::test]
async fn busy_turn_defers_delivery_human_overtakes_with_grace_and_worker_events_coalesce() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-q", "QueueProj", &repo).await;
    harness.pty().set_cold_boot(true);

    let bot_id = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-q",
            "nickname": "AgyBusy",
            "engine": "agy",
            "role": "worker"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Boot to Idle first, then enter Running (`esc to cancel`).
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"? for shortcuts\r\n".to_vec()));
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[Hrunning command\r\nesc to cancel\r\n".to_vec()));

    // Enqueue 2 PRIORITY_WORKER bot inbox events + 1 PRIORITY_HUMAN chat event while busy.
    for tag in ["w1", "w2"] {
        let r = http_req(
            addr,
            Method::POST,
            "/api/v1/inbox",
            None,
            Some(json!({
                "scope": "bot",
                "target_bot_id": bot_id,
                "project_id": "proj-q",
                "category": "request",
                "payload_json": format!("{{\"msg\":\"{tag}\"}}"),
                "priority": 10
            })),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    let h = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-q",
            "sender_id": "human",
            "content": "@AgyBusy human-urgent"
        })),
    )
    .await;
    assert_eq!(h.status, StatusCode::OK, "{}", h.text());

    // While Running, tick() must deliver 0 bytes and keep all events pending.
    harness.tick().await;
    assert!(
        harness.pty().sent_bytes(&bot_id).is_empty(),
        "busy PTY must never receive mid-turn injections"
    );

    // Return to Idle -> first tick delivers ONLY PRIORITY_HUMAN and arms post-delivery grace.
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[H? for shortcuts\r\n".to_vec()));
    harness.tick().await;
    let first = String::from_utf8_lossy(&harness.pty().sent_bytes(&bot_id)).to_string();
    assert!(first.contains("human-urgent"), "expected PRIORITY_HUMAN first: {first}");
    assert!(!first.contains("w1") && !first.contains("w2"), "must not mix worker events into human turn: {first}");

    // Immediate second tick within post_delivery_grace (1500ms) must NOT blast worker events yet.
    let len_after_human = harness.pty().sent_bytes(&bot_id).len();
    harness.tick().await;
    assert_eq!(
        harness.pty().sent_bytes(&bot_id).len(),
        len_after_human,
        "post_delivery_grace must hold queued worker events while CLI starts human turn"
    );

    // Simulate turn completion (Active -> Idle clears delivery_inflight_until): both worker events
    // coalesce into a single delivery turn.
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[Hrunning\r\nesc to cancel\r\n".to_vec()));
    harness
        .pty()
        .emit_output(&bot_id, PtyOutputMsg::Data(b"\x1b[2J\x1b[H? for shortcuts\r\n".to_vec()));
    harness.tick().await;
    let second = String::from_utf8_lossy(&harness.pty().sent_bytes(&bot_id)[len_after_human..]).to_string();
    assert!(
        second.contains("w1") && second.contains("w2"),
        "queued same-priority worker events must coalesce into one turn: {second}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn agy_worker_request_wake_includes_imperative_bootstrap_and_headless_pow_directive() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-agy", "AgyProj", &repo).await;

    let agy_id = http_req(
        addr,
        Method::POST,
        "/api/v1/bots",
        None,
        Some(json!({
            "project_id": "proj-agy",
            "nickname": "AgyWorker",
            "engine": "agy",
            "role": "worker"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    harness
        .pty()
        .emit_output(&agy_id, PtyOutputMsg::Data(b"? for shortcuts\r\n".to_vec()));
    harness.tick().await;

    let send = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": agy_id,
            "project_id": "proj-agy",
            "category": "request",
            "payload_json": "{\"task_id\":\"t-1\",\"brief\":\"build run.sh\"}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(send.status, StatusCode::OK, "{}", send.text());
    harness.tick().await;

    let delivered = String::from_utf8_lossy(&harness.pty().sent_bytes(&agy_id)).to_string();
    assert!(
        delivered.contains("Headless session rule: read Context file first"),
        "non-native turn-1 bootstrap must be imperative: {delivered}"
    );
    assert!(
        delivered.contains("Headless Worker") && delivered.contains("swarmoo task pow"),
        "CLI worker Request wake must include Headless Worker + swarmoo task pow directive: {delivered}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn cjk_mentions_wake_exact_targets_and_done_task_review_is_idempotent() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-p9", "P9Proj", &repo).await;

    let spawn = |nickname: &str, engine: &str, role: &str| {
        let nickname = nickname.to_string();
        let engine = engine.to_string();
        let role = role.to_string();
        async move {
            http_req(
                addr,
                Method::POST,
                "/api/v1/bots",
                None,
                Some(json!({
                    "project_id": "proj-p9",
                    "nickname": nickname,
                    "engine": engine,
                    "role": role
                })),
            )
            .await
            .json()["id"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };

    let cody_id = spawn("Cody", "codex", "worker").await;
    let p3_id = spawn("p3-worker", "agy", "worker").await;
    for id in [&cody_id, &p3_id] {
        harness
            .pty()
            .emit_output(id, PtyOutputMsg::Data(b"? for shortcuts\r\n".to_vec()));
    }
    harness.tick().await;

    // 1. CJK punctuation between adjacent mentions (`@Cody、@p3-worker`) wakes both.
    let c1 = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-p9",
            "sender_id": "human",
            "content": "\u{8bf7} @Cody\u{3001}@p3-worker \u{5404}\u{5728} #main \u{56de}\u{590d}"
        })),
    )
    .await;
    assert_eq!(c1.status, StatusCode::OK, "{}", c1.text());
    harness.tick().await;
    harness.tick().await;
    assert!(!harness.pty().sent_bytes(&cody_id).is_empty(), "Cody must wake on `@Cody、@p3-worker`");
    assert!(!harness.pty().sent_bytes(&p3_id).is_empty(), "p3-worker must wake on `@Cody、@p3-worker`");

    // 2. Email (`dev@codex.io`) must wake 0 bots.
    let cody_before = harness.pty().sent_bytes(&cody_id).len();
    let p3_before = harness.pty().sent_bytes(&p3_id).len();
    let c2 = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-p9",
            "sender_id": "human",
            "content": "mail dev@codex.io and @Cod"
        })),
    )
    .await;
    assert_eq!(c2.status, StatusCode::OK, "{}", c2.text());
    harness.tick().await;
    harness.tick().await;
    assert_eq!(harness.pty().sent_bytes(&cody_id).len(), cody_before, "email/@Cod must not wake Cody");
    assert_eq!(harness.pty().sent_bytes(&p3_id).len(), p3_before, "email/@Cod must not wake p3-worker");

    // 3. Repeat task_review(approved=true) on Done task is idempotent; approved=false returns 409 Conflict.
    let task_id = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "project_id": "proj-p9",
            "title": "sha256",
            "assignee_bot_id": cody_id,
            "status": "ready_for_review"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let first_ok = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({ "summary": "lgtm", "findings": [] })),
    )
    .await;
    assert_eq!(first_ok.status, StatusCode::OK, "{}", first_ok.text());
    assert_eq!(first_ok.json()["status"], "done");

    let user_deliverables_before = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=proj-p9",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .iter()
    .filter(|it| it["category"] == "deliverable")
    .count();
    let bot_deliverables_before = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=bot&project_id=proj-p9",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .iter()
    .filter(|it| it["category"] == "deliverable")
    .count();

    let second_ok = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({ "summary": "duplicate ok", "findings": [] })),
    )
    .await;
    assert_eq!(second_ok.status, StatusCode::OK, "{}", second_ok.text());
    assert_eq!(second_ok.json()["status"], "done");

    let user_deliverables_after = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=proj-p9",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .iter()
    .filter(|it| it["category"] == "deliverable")
    .count();
    let bot_deliverables_after = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=bot&project_id=proj-p9",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .iter()
    .filter(|it| it["category"] == "deliverable")
    .count();
    assert_eq!(user_deliverables_after, user_deliverables_before, "repeat approve must not emit duplicate user deliverable");
    assert_eq!(bot_deliverables_after, bot_deliverables_before, "repeat approve must not emit duplicate admin deliverable");

    let reject_done = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/tasks/{task_id}/review"),
        None,
        Some(json!({
            "summary": "too late",
            "findings": [{ "severity": "blocker", "file": "file.rs", "line": 1, "rationale": "too late" }]
        })),
    )
    .await;
    assert_eq!(reject_done.status, StatusCode::CONFLICT, "{}", reject_done.text());

    harness.shutdown().await;
}

#[tokio::test]
async fn api_v2_scheduler_workers_leases_and_api_md_parity() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    // Default ProjectUpsert spawns zero resident Admin bots.
    create_project(addr, "proj-v2", "V2", &repo).await;
    let bots = http_req(addr, Method::GET, "/api/v1/bots?project_id=proj-v2", None, None)
        .await
        .json();
    assert_eq!(bots.as_array().unwrap().len(), 0);

    // Lane C without spec_key returns 400 spec_required_for_full_lane.
    let bad_lane_c = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({ "project_id": "proj-v2", "title": "Critical", "lane": "full" })),
    )
    .await;
    assert_eq!(bad_lane_c.status, StatusCode::BAD_REQUEST, "{}", bad_lane_c.text());
    assert_eq!(bad_lane_c.json()["error"]["code"], "spec_required_for_full_lane");

    // DAG cycle returns 400 invalid_dag_cycle.
    let t_a = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({ "id": "cyc-a", "project_id": "proj-v2", "title": "A" })),
    )
    .await;
    assert_eq!(t_a.status, StatusCode::OK);
    let t_b = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({ "id": "cyc-b", "project_id": "proj-v2", "title": "B", "deps": ["cyc-a"] })),
    )
    .await;
    assert_eq!(t_b.status, StatusCode::OK);
    let cyc = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({ "id": "cyc-a", "project_id": "proj-v2", "title": "A", "deps": ["cyc-b"] })),
    )
    .await;
    assert_eq!(cyc.status, StatusCode::BAD_REQUEST, "{}", cyc.text());
    assert_eq!(cyc.json()["error"]["code"], "invalid_dag_cycle");

    // Structured review blocker -> adjudicate drop -> auto-complete Done!
    let t_rev = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({ "id": "rev-1", "project_id": "proj-v2", "title": "Reviewable", "status": "ready_for_review" })),
    )
    .await;
    assert_eq!(t_rev.status, StatusCode::OK);
    let rev = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks/rev-1/review",
        None,
        Some(json!({
            "summary": "one blocker",
            "findings": [{ "severity": "blocker", "file": "src/lib.rs", "line": 1, "rationale": "fp" }]
        })),
    )
    .await;
    assert_eq!(rev.status, StatusCode::OK, "{}", rev.text());
    let adj = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks/rev-1/findings/1/0/adjudicate",
        None,
        Some(json!({ "adjudication": "drop", "note": "false positive" })),
    )
    .await;
    assert_eq!(adj.status, StatusCode::OK, "{}", adj.text());
    assert_eq!(adj.json()["status"], "done");

    // Ratchets, workers, leases routes respond cleanly.
    let ratchets = http_req(addr, Method::POST, "/api/v1/tasks/rev-1/ratchets/run", None, None).await;
    assert_eq!(ratchets.status, StatusCode::OK, "{}", ratchets.text());
    let workers = http_req(addr, Method::GET, "/api/v1/workers?project_id=proj-v2", None, None).await;
    assert_eq!(workers.status, StatusCode::OK);
    let missing_term = http_req(addr, Method::GET, "/api/v1/workers/no-such-run/terminal", None, None).await;
    assert_eq!(missing_term.status, StatusCode::NOT_FOUND);
    let missing_cancel = http_req(addr, Method::POST, "/api/v1/workers/no-such-run/cancel", None, None).await;
    assert_eq!(missing_cancel.status, StatusCode::NOT_FOUND);
    let leases = http_req(addr, Method::GET, "/api/v1/leases?project_id=proj-v2", None, None).await;
    assert_eq!(leases.status, StatusCode::OK);

    // Embedded /api.md parity check.
    let api_md = http_req(addr, Method::GET, "/api.md", None, None).await.text();
    for route in [
        "/api/v1/capabilities",
        "/api/v1/capabilities/bindings",
        "/api/v1/capabilities/preview",
        "/api/v1/capabilities/skills/import",
        "/api/v1/tasks/:task_id/findings/:round/:idx/adjudicate",
        "/api/v1/tasks/:task_id/ratchets/run",
        "/api/v1/workers",
        "/api/v1/workers/:run_id/terminal",
        "/api/v1/workers/:run_id/cancel",
        "/api/v1/leases",
    ] {
        assert!(api_md.contains(route), "docs/api.md missing {route}");
    }
    assert!(!api_md.contains("### `GET /api/v1/prompts`"));
    assert!(!api_md.contains("### `POST /api/v1/prompts/"));

    harness.shutdown().await;
}

#[tokio::test]
async fn cross_project_inbox_and_chat_mentions_route_and_normalize_canonically() {
    let dir = TempDir::new().unwrap();
    let repo_a = dir.path().join("repo-a");
    let repo_b = dir.path().join("repo-b");
    init_git_repo(&repo_a);
    init_git_repo(&repo_b);

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project_with_admin(addr, "proj-a", "Alpha", &repo_a).await;
    create_project_with_admin(addr, "proj-b", "Beta", &repo_b).await;

    let admin_a = http_req(addr, Method::GET, "/api/v1/bots?project_id=proj-a", None, None)
        .await
        .json()
        .as_array()
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let admin_b = http_req(addr, Method::GET, "/api/v1/bots?project_id=proj-b", None, None)
        .await
        .json()
        .as_array()
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for id in [&admin_a, &admin_b] {
        harness
            .pty()
            .emit_output(id, PtyOutputMsg::Data(b"? for shortcuts\r\n".to_vec()));
    }
    harness.tick().await;

    // 1. Cross-project Inbox from proj-b's Admin to "proj-a:Admin" (while passing sender's project_id="proj-b")
    //    must normalize project_id to "proj-a" and wake admin_a with "proj-b:Admin" reply instructions.
    let send = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "scope": "bot",
            "target_bot_id": "proj-a:Admin",
            "project_id": "proj-b",
            "sender_bot_id": admin_b,
            "category": "request",
            "payload_json": "{\"ask\":\"status\"}",
            "priority": 10
        })),
    )
    .await;
    assert_eq!(send.status, StatusCode::OK, "{}", send.text());
    let created = send.json();
    assert_eq!(created["project_id"], "proj-a", "must file under target project proj-a");
    assert_eq!(created["target_bot_id"], admin_a);
    harness.tick().await;
    let wake_a = String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_a)).to_string();
    assert!(
        wake_a.contains("Cross-Project Inbox") && wake_a.contains("proj-b:Admin"),
        "expected cross-project inbox wake with reply hint: {wake_a}"
    );

    // 2. Cross-project chat mention `@proj-a:Admin` in proj-b wakes admin_a (not admin_b) with origin context.
    let a_before = harness.pty().sent_bytes(&admin_a).len();
    let b_before = harness.pty().sent_bytes(&admin_b).len();
    let chat = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-b",
            "sender_id": "human",
            "content": "@proj-a:Admin please aggregate"
        })),
    )
    .await;
    assert_eq!(chat.status, StatusCode::OK, "{}", chat.text());
    harness.tick().await;
    let chat_wake_a = String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_a)[a_before..]).to_string();
    assert!(
        chat_wake_a.contains("Cross-Project Chat from proj-b") && chat_wake_a.contains("proj-b"),
        "expected cross-project chat wake: {chat_wake_a}"
    );
    assert_eq!(
        harness.pty().sent_bytes(&admin_b).len(),
        b_before,
        "local proj-b Admin must not wake when only @proj-a:Admin was mentioned"
    );

    // 3. Direct cross-project reply from admin_a into proj-b labels sender as "proj-a:Admin".
    let b_before_reply = harness.pty().sent_bytes(&admin_b).len();
    let reply = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-b",
            "sender_id": admin_a,
            "content": "@Admin all 9 suites green"
        })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    harness.tick().await;
    let reply_wake_b =
        String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_b)[b_before_reply..]).to_string();
    assert!(
        reply_wake_b.contains("from proj-a:Admin"),
        "cross-project sender must be labeled proj-a:Admin to prevent collision: {reply_wake_b}"
    );

    // 4. Qualified `@proj-a:Admin` posted directly into proj-a's #main wakes admin_a,
    //    and combining with `@Admin` wakes admin_a exactly once (no duplicate).
    let a_before_qual = harness.pty().sent_bytes(&admin_a).len();
    let qual_only = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-a",
            "sender_id": admin_b,
            "content": "@proj-a:Admin status check"
        })),
    )
    .await;
    assert_eq!(qual_only.status, StatusCode::OK, "{}", qual_only.text());
    harness.tick().await;
    let qual_only_wake =
        String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_a)[a_before_qual..]).to_string();
    assert!(
        qual_only_wake.contains("status check"),
        "qualified @proj-a:Admin posted directly into proj-a must wake admin_a: {qual_only_wake}"
    );
    let a_before_dup = harness.pty().sent_bytes(&admin_a).len();
    let qual = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-a",
            "sender_id": admin_b,
            "content": "@proj-a:Admin @Admin please confirm"
        })),
    )
    .await;
    assert_eq!(qual.status, StatusCode::OK, "{}", qual.text());
    harness.tick().await;
    harness.tick().await;
    let qual_wake_a =
        String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_a)[a_before_dup..]).to_string();
    assert_eq!(
        qual_wake_a.matches("please confirm").count(),
        1,
        "qualified @proj-a:Admin + @Admin must wake admin_a exactly once: {qual_wake_a}"
    );

    // 5. Unmentioned cross-project reply posted into proj-b's #main default-wakes proj-b's Admin.
    let b_before_unm = harness.pty().sent_bytes(&admin_b).len();
    let unmentioned = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-b",
            "sender_id": admin_a,
            "content": "summary without mention"
        })),
    )
    .await;
    assert_eq!(unmentioned.status, StatusCode::OK, "{}", unmentioned.text());
    harness.tick().await;
    let unm_wake_b =
        String::from_utf8_lossy(&harness.pty().sent_bytes(&admin_b)[b_before_unm..]).to_string();
    assert!(
        unm_wake_b.contains("from proj-a:Admin") && unm_wake_b.contains("summary without mention"),
        "unmentioned cross-project post must default-wake destination Admin: {unm_wake_b}"
    );

    // 6. Untrusted actor_id (including spoofed "human") with custom ratchets returns 403.
    let spoof = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "project_id": "proj-a",
            "title": "Spoofed ratchet",
            "actor_id": "human",
            "ratchets": [{ "id": "r1", "command": "true", "args": [], "timeout_secs": 10 }]
        })),
    )
    .await;
    assert_eq!(spoof.status, StatusCode::FORBIDDEN, "{}", spoof.text());

    // 7. ChatPost accepts sender_bot_id alias and InboxResolve merges structured `choice` into note.
    let daemon_chat = http_req(
        addr,
        Method::POST,
        "/api/v1/chat",
        None,
        Some(json!({
            "project_id": "proj-a",
            "channel_id": "main",
            "sender_bot_id": "daemon",
            "content": "Structured system notice"
        })),
    )
    .await;
    assert_eq!(daemon_chat.status, StatusCode::OK, "{}", daemon_chat.text());
    assert_eq!(daemon_chat.json()["sender_bot_id"], "daemon");

    let dec_inb = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "project_id": "proj-a",
            "scope": "user",
            "category": "decision",
            "priority": 1,
            "payload_json": r#"{"question":"Pick key case","options":["snake_case","camelCase"]}"#
        })),
    )
    .await;
    assert_eq!(dec_inb.status, StatusCode::OK, "{}", dec_inb.text());
    let dec_id = dec_inb.json()["id"].as_str().unwrap().to_string();
    let dec_res = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{dec_id}/resolve"),
        None,
        Some(json!({
            "approved": true,
            "choice": "snake_case",
            "note": "matches Rust serde"
        })),
    )
    .await;
    assert_eq!(dec_res.status, StatusCode::OK, "{}", dec_res.text());
    assert_eq!(dec_res.json()["status"], "approved");
    let resolved_payload: serde_json::Value = serde_json::from_str(
        dec_res.json()["payload_json"]
            .as_str()
            .expect("resolved payload_json string"),
    )
    .expect("valid json payload");
    assert_eq!(
        resolved_payload["resolution_note"],
        "choice: snake_case — matches Rust serde"
    );

    let listed_inbox = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=proj-a",
        None,
        None,
    )
    .await;
    assert_eq!(listed_inbox.status, StatusCode::OK, "{}", listed_inbox.text());
    let persisted = listed_inbox
        .json()
        .as_array()
        .expect("inbox array")
        .iter()
        .find(|it| it["id"] == dec_id)
        .expect("resolved decision item in inbox listing")
        .clone();
    let persisted_payload: serde_json::Value =
        serde_json::from_str(persisted["payload_json"].as_str().unwrap()).unwrap();
    assert_eq!(
        persisted_payload["resolution_note"],
        "choice: snake_case — matches Rust serde"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn v2_ux_batch_projects_pack_import_task_cancel_delete_and_inbox_reopen() {
    let dir = TempDir::new().unwrap();
    let repo_a = dir.path().join("repo-a");
    let repo_b = dir.path().join("repo-b");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;

    // 1. Batch project upsert + WorkspaceChanged event.
    let batch = http_req(
        addr,
        Method::POST,
        "/api/v1/projects/batch",
        None,
        Some(json!({
            "projects": [
                { "id": "p-batch-1", "name": "Batch One", "primary_repo_path": repo_a },
                { "id": "p-batch-2", "name": "Batch Two", "primary_repo_path": repo_b }
            ]
        })),
    )
    .await;
    assert_eq!(batch.status, StatusCode::OK, "{}", batch.text());
    let projects = batch.json();
    assert_eq!(projects.as_array().unwrap().len(), 2);

    let events = http_req(addr, Method::GET, "/api/v1/events?since=0&limit=50", None, None).await;
    assert_eq!(events.status, StatusCode::OK);
    let ev_text = events.text();
    assert!(
        ev_text.contains("WorkspaceChanged"),
        "expected WorkspaceChanged event after batch project upsert: {ev_text}"
    );

    // 2. Skill pack import (skipping hidden dir) + missing dir returns 400 invalid_skill_dir.
    let missing = dir.path().join("no-such-skill-dir");
    let miss_resp = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/skills/import",
        None,
        Some(json!({ "src_dir": missing, "layer": "global" })),
    )
    .await;
    assert_eq!(miss_resp.status, StatusCode::BAD_REQUEST, "{}", miss_resp.text());
    assert_eq!(miss_resp.json()["error"]["code"], "invalid_skill_dir");

    let pack_dir = dir.path().join("pack");
    std::fs::create_dir_all(pack_dir.join(".agy-memory")).unwrap();
    let s1 = pack_dir.join("alpha-pack");
    let s2 = pack_dir.join("beta-pack");
    std::fs::create_dir_all(s1.join("scripts")).unwrap();
    std::fs::create_dir_all(&s2).unwrap();
    std::fs::write(
        s1.join("SKILL.md"),
        "---\nname: alpha-pack\ndescription: Alpha pack\ndefault_mode: on_demand\n---\nalpha\n",
    )
    .unwrap();
    std::fs::write(s1.join("scripts/check.sh"), "#!/bin/sh\necho ok\n").unwrap();
    std::fs::write(
        s2.join("SKILL.md"),
        "---\nname: beta-pack\ndescription: Beta pack\ndefault_mode: on_demand\n---\nbeta\n",
    )
    .unwrap();

    let imp = http_req(
        addr,
        Method::POST,
        "/api/v1/capabilities/skills/import",
        None,
        Some(json!({ "src_dir": pack_dir, "layer": "global" })),
    )
    .await;
    assert_eq!(imp.status, StatusCode::OK, "{}", imp.text());
    assert_eq!(imp.json()["asset"]["id"], "alpha-pack");
    assert_eq!(
        imp.json()["imported_ids"],
        json!(["alpha-pack", "beta-pack"])
    );
    assert_eq!(imp.json()["batch"].as_array().unwrap().len(), 2);

    let caps = http_req(
        addr,
        Method::GET,
        "/api/v1/capabilities?kind=skill",
        None,
        None,
    )
    .await
    .json();
    let alpha_entry = caps
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "alpha-pack")
        .expect("alpha-pack in capabilities list");
    assert_eq!(alpha_entry["script_trust"], "untrusted");
    assert!(
        caps.as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "beta-pack"),
        "beta-pack missing from capabilities list"
    );

    // 3. TaskCancel on non-running pending task succeeds without Blocker spam; Done -> 409; missing -> 404.
    let task_resp = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": "t-cancel-me",
            "project_id": "p-batch-1",
            "title": "Cancelable pending task",
            "lane": "fast",
            "status": "pending"
        })),
    )
    .await;
    assert_eq!(task_resp.status, StatusCode::OK, "{}", task_resp.text());

    let inbox_before = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=p-batch-1",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .len();

    let cancelled = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks/t-cancel-me/cancel",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    assert_eq!(cancelled.json()["status"], "escalated");
    assert_eq!(cancelled.json()["pow_status"], "cancelled");

    let inbox_after = http_req(
        addr,
        Method::GET,
        "/api/v1/inbox?scope=user&project_id=p-batch-1",
        None,
        None,
    )
    .await
    .json()
    .as_array()
    .unwrap()
    .len();
    assert_eq!(inbox_after, inbox_before, "TaskCancel must not emit blocker spam");

    let cancel_missing = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks/no-such-task/cancel",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(cancel_missing.status, StatusCode::NOT_FOUND);

    let done_task = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks",
        None,
        Some(json!({
            "id": "t-done",
            "project_id": "p-batch-1",
            "title": "Already done",
            "lane": "fast",
            "status": "done"
        })),
    )
    .await;
    assert_eq!(done_task.status, StatusCode::OK);
    let cancel_done = http_req(
        addr,
        Method::POST,
        "/api/v1/tasks/t-done/cancel",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(cancel_done.status, StatusCode::CONFLICT);

    // 4. TaskDelete removes row.
    let deleted = http_req(addr, Method::DELETE, "/api/v1/tasks/t-cancel-me", None, None).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.text());
    let listed = http_req(
        addr,
        Method::GET,
        "/api/v1/tasks?task_id=t-cancel-me",
        None,
        None,
    )
    .await;
    assert_eq!(listed.json().as_array().unwrap().len(), 0);

    // 5. InboxReopen works for Blocker & regular Decision, returns 409 for Approval & single_engine_race_confirm.
    let blocker_id = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "project_id": "p-batch-1",
            "scope": "user",
            "category": "blocker",
            "priority": 1,
            "payload_json": r#"{"kind":"note","summary":"dismissable"}"#
        })),
    )
    .await
    .json()["id"]
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(
        http_req(
            addr,
            Method::POST,
            &format!("/api/v1/inbox/{blocker_id}/resolve"),
            None,
            Some(json!({ "approved": true })),
        )
        .await
        .status,
        StatusCode::OK
    );
    let reopened = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{blocker_id}/reopen"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(reopened.status, StatusCode::OK, "{}", reopened.text());
    assert_eq!(reopened.json()["status"], "pending");

    let approval_id = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "project_id": "p-batch-1",
            "scope": "user",
            "category": "approval",
            "priority": 1,
            "payload_json": r#"{"kind":"cli_prompt"}"#
        })),
    )
    .await
    .json()["id"]
    .as_str()
    .unwrap()
    .to_string();
    let _ = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{approval_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    let reopen_app = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{approval_id}/reopen"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(reopen_app.status, StatusCode::CONFLICT, "{}", reopen_app.text());

    let race_dec_id = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        None,
        Some(json!({
            "project_id": "p-batch-1",
            "scope": "user",
            "category": "decision",
            "priority": 1,
            "payload_json": r#"{"kind":"single_engine_race_confirm","task_id":"t-done"}"#
        })),
    )
    .await
    .json()["id"]
    .as_str()
    .unwrap()
    .to_string();
    let _ = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{race_dec_id}/resolve"),
        None,
        Some(json!({ "approved": true })),
    )
    .await;
    let reopen_race = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{race_dec_id}/reopen"),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(reopen_race.status, StatusCode::CONFLICT, "{}", reopen_race.text());

    // 6. docs/api.md lists all new routes.
    let api_md = http_req(addr, Method::GET, "/api.md", None, None).await.text();
    for route in [
        "/api/v1/projects/batch",
        "/api/v1/tasks/:task_id/cancel",
        "DELETE /api/v1/tasks/:task_id",
        "/api/v1/inbox/:item_id/reopen",
        "invalid_skill_dir",
        "WorkspaceChanged",
    ] {
        assert!(api_md.contains(route), "docs/api.md missing {route}");
    }

    harness.shutdown().await;
}

#[tokio::test]
async fn orchestration_lifecycle_goals_alias_workers_filter_and_sse_events() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-orch", "Orch", &repo).await;

    // Subscribe to SSE before emitting orchestration mutations.
    let mut sse = TcpStream::connect(addr).await.unwrap();
    sse.write_all(
        format!("GET /api/v1/events/stream HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Goal alias rejects missing CompletionCriterion with 400 goal_requires_completion_criterion.
    let bad_goal = http_req(
        addr,
        Method::POST,
        "/api/v1/goals",
        None,
        Some(json!({
            "project_id": "proj-orch",
            "objective": "Ship cleanly",
            "criteria": []
        })),
    )
    .await;
    assert_eq!(bad_goal.status, StatusCode::BAD_REQUEST, "{}", bad_goal.text());
    assert_eq!(bad_goal.json()["error"]["code"], "goal_requires_completion_criterion");

    // POST /api/v1/goals normalizes to strategy=teamwork, entry_alias="goal" even if strategy omitted.
    let goal = http_req(
        addr,
        Method::POST,
        "/api/v1/goals",
        None,
        Some(json!({
            "project_id": "proj-orch",
            "objective": "Ensure README exists",
            "criteria": [{ "kind": "file_exists", "path": "src/lib.rs" }],
            "config": { "max_generations": 4 }
        })),
    )
    .await;
    assert_eq!(goal.status, StatusCode::OK, "{}", goal.text());
    let goal_json = goal.json();
    let run_id = goal_json["summary"]["id"].as_str().unwrap().to_string();
    assert_eq!(goal_json["summary"]["strategy"], "teamwork");
    assert_eq!(goal_json["summary"]["entry_alias"], "goal");
    assert_eq!(goal_json["summary"]["status"], "running");
    assert_eq!(goal_json["milestones"][0]["id"], "ms-goal-1");

    // Start a regular teamwork run via POST /api/v1/orchestrations (empty milestones -> planning).
    let tw = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        None,
        Some(json!({
            "project_id": "proj-orch",
            "strategy": "teamwork",
            "objective": "Regular teamwork"
        })),
    )
    .await;
    assert_eq!(tw.status, StatusCode::OK, "{}", tw.text());
    let tw_id = tw.json()["summary"]["id"].as_str().unwrap().to_string();
    assert_eq!(tw.json()["summary"]["strategy"], "teamwork");
    assert!(tw.json()["summary"]["entry_alias"].is_null());

    // GET /api/v1/orchestrations?strategy=goal filters strictly by entry_alias="goal".
    let goals_only = http_req(
        addr,
        Method::GET,
        "/api/v1/orchestrations?project_id=proj-orch&strategy=goal&status=running&limit=10",
        None,
        None,
    )
    .await;
    assert_eq!(goals_only.status, StatusCode::OK, "{}", goals_only.text());
    let arr = goals_only.json();
    let list = arr.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], run_id);

    // GET /api/v1/orchestrations/:run_id returns full detail.
    let detail = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/orchestrations/{run_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.text());
    assert_eq!(detail.json()["summary"]["id"], run_id);

    // Pause -> Resume (with steering_note, add_constraints, budget_top_up) -> Rotate -> Handoffs -> Cancel.
    let paused = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/pause"),
        None,
        Some(json!({ "reason": "check progress" })),
    )
    .await;
    assert_eq!(paused.status, StatusCode::OK, "{}", paused.text());
    assert_eq!(paused.json()["summary"]["status"], "paused");

    let resumed = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/resume"),
        None,
        Some(json!({
            "steering_note": "keep diff tight",
            "add_constraints": ["no unsafe"],
            "budget_top_up": { "extra_generations": 2 }
        })),
    )
    .await;
    assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
    assert_eq!(resumed.json()["summary"]["status"], "running");
    assert_eq!(resumed.json()["audit_config_version"], 2);

    let rotated = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/rotate"),
        None,
        Some(json!({ "reason": "manual_test" })),
    )
    .await;
    assert_eq!(rotated.status, StatusCode::OK, "{}", rotated.text());
    let handoff = rotated.json();
    let handoff_id = handoff["id"].as_str().unwrap().to_string();
    let handoff_gen = handoff["generation_to"].as_u64().unwrap();

    let ho_by_gen = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/orchestrations/{run_id}/handoffs?generation={handoff_gen}"),
        None,
        None,
    )
    .await;
    assert_eq!(ho_by_gen.status, StatusCode::OK, "{}", ho_by_gen.text());
    assert_eq!(ho_by_gen.json()["id"], handoff_id);

    let ho_by_id = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/orchestrations/{run_id}/handoffs?handoff_id={handoff_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(ho_by_id.status, StatusCode::OK, "{}", ho_by_id.text());
    assert_eq!(ho_by_id.json()["id"], handoff_id);

    let bad_gen = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/orchestrations/{run_id}/handoffs?generation=abc"),
        None,
        None,
    )
    .await;
    assert_eq!(bad_gen.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_gen.json()["error"]["code"], "invalid_input");

    // GET /api/v1/workers?orchestration_run_id=... filters worker runs cleanly.
    let now = harness.core().now_utc_ts();
    for (wid, orid) in [("w-orch-1", Some(run_id.clone())), ("w-orch-2", Some(tw_id.clone()))] {
        harness
            .core()
            .store()
            .upsert_worker_run(swarmoo_core::WorkerRunRecord {
                id: wid.into(),
                project_id: "proj-orch".into(),
                task_id: "ms-goal-1".into(),
                parent_run_id: None,
                attempt: 1,
                role: swarmoo_core::WorkerRunRole::Implementer,
                engine: swarmoo_core::EngineKind::ClaudeCode,
                model: None,
                effort: None,
                cli_session_id: None,
                worktree_path: repo.clone(),
                branch: None,
                bundle_hash: "0".repeat(64),
                read_only: false,
                status: swarmoo_core::WorkerRunStatus::Succeeded,
                exit_code: Some(0),
                input_tokens: 0,
                output_tokens: 0,
                fallback_warning: None,
                error_summary: None,
                started_at: now,
                finished_at: Some(now),
                orchestration_run_id: orid,
                milestone_id: None,
                generation: None,
            })
            .await
            .unwrap();
    }
    let filtered_workers = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/workers?orchestration_run_id={run_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(filtered_workers.status, StatusCode::OK, "{}", filtered_workers.text());
    let fw = filtered_workers.json();
    let fw_arr = fw.as_array().unwrap();
    assert!(!fw_arr.is_empty());
    assert!(fw_arr.iter().all(|w| w["orchestration_run_id"] == run_id));
    assert!(fw_arr.iter().any(|w| w["id"] == "w-orch-1"));
    assert!(!fw_arr.iter().any(|w| w["id"] == "w-orch-2"));

    let cancelled = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/cancel"),
        None,
        None,
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    assert_eq!(cancelled.json()["summary"]["status"], "cancelled");

    // Emit the remaining milestone/audit/bus event variants to confirm SSE streams all 5 orchestration events.
    harness
        .core()
        .emit_event(IpcEvent::OrchestrationMilestoneUpdated {
            run_id: run_id.clone(),
            milestone: swarmoo_core::MilestoneRecord {
                run_id: run_id.clone(),
                id: "ms-goal-1".into(),
                seq_order: 1,
                title: "probe".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: swarmoo_core::MilestoneExecutionMode::SingleWorker,
                scope: "ms-goal-1".into(),
                write_allowlist: vec![],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: vec![AuditLayer::DeterministicRatchet],
                criteria: vec![],
                ratchet_ids: vec![],
                status: swarmoo_core::MilestoneStatus::Auditing,
                audit_attempts: 1,
                audit_base_commit_sha: None,
                checkpoint_commit_sha: None,
                worktree_path: None,
                updated_at: now,
            },
        });
    harness
        .core()
        .emit_event(IpcEvent::OrchestrationAuditRecorded {
            run_id: run_id.clone(),
            milestone_scope: "ms-goal-1".into(),
            layer: AuditLayer::DeterministicRatchet,
            attempt: 1,
            approved: true,
        });
    harness
        .core()
        .emit_event(IpcEvent::SwarmBusMessageAdded(swarmoo_core::SwarmBusMessage {
            run_id: run_id.clone(),
            seq: 99,
            channel: "general".into(),
            sender_id: "human".into(),
            kind: swarmoo_core::SwarmBusKind::Progress,
            content: "sse-probe".into(),
            mentions: vec![],
            reply_to_seq: None,
            requires_ack: false,
            acked_by: vec![],
            created_at: now,
        }));

    let mut sse_buf = String::new();
    let mut chunk = vec![0u8; 8192];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if [
            "OrchestrationUpdated",
            "OrchestrationMilestoneUpdated",
            "OrchestrationGenerationRotated",
            "OrchestrationAuditRecorded",
            "SwarmBusMessageAdded",
        ]
        .iter()
        .all(|k| sse_buf.contains(k))
        {
            break;
        }
        match tokio::time::timeout(Duration::from_millis(200), sse.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => sse_buf.push_str(&String::from_utf8_lossy(&chunk[..n])),
            _ => break,
        }
    }
    for ev_name in [
        "OrchestrationUpdated",
        "OrchestrationMilestoneUpdated",
        "OrchestrationGenerationRotated",
        "OrchestrationAuditRecorded",
        "SwarmBusMessageAdded",
    ] {
        assert!(
            sse_buf.contains(ev_name),
            "SSE stream missing {ev_name}; got:\n{sse_buf}"
        );
    }

    harness.shutdown().await;
}

#[tokio::test]
async fn orchestration_plan_ratchet_audit_adjudicate_and_swarm_bus_routes() {
    use swarmoo_daemon::orchestrator::auth::WorkerTokenBinding;
    use swarmoo_daemon::orchestrator::audit::run_milestone_layer1;

    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-tw", "TW", &repo).await;

    // 1. Planning -> Plan proposal (with ProposedRatchet) -> Approve plan -> PendingRatchetApproval -> Approve ratchet.
    let tw = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        None,
        Some(json!({
            "project_id": "proj-tw",
            "strategy": "teamwork",
            "objective": "Ship audited milestone",
            "config": {
                "require_plan_approval": true,
                "protected_paths": ["Cargo.lock"]
            }
        })),
    )
    .await;
    assert_eq!(tw.status, StatusCode::OK, "{}", tw.text());
    let run_id = tw.json()["summary"]["id"].as_str().unwrap().to_string();

    // Forbidden security downgrade from Planner worker token -> 403 forbidden_security_downgrade.
    let planner_tok = harness.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-planner".into(),
        role: swarmoo_core::WorkerRunRole::Planner,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: None,
    });
    let downgrade = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/plan"),
        None,
        Some(&planner_tok),
        Some(json!({
            "milestones": [{
                "id": "ms-1",
                "seq_order": 1,
                "title": "bad",
                "allow_test_modification": true
            }]
        })),
    )
    .await;
    assert_eq!(downgrade.status, StatusCode::FORBIDDEN, "{}", downgrade.text());
    assert_eq!(downgrade.json()["error"]["code"], "forbidden_security_downgrade");

    // Valid plan proposal with a ProposedRatchet.
    let planned = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/plan"),
        None,
        Some(json!({
            "summary": "initial plan",
            "milestones": [{
                "id": "ms-1",
                "seq_order": 1,
                "title": "first",
                "write_allowlist": ["src/**"],
                "protected_paths": ["Cargo.lock"]
            }],
            "proposed_ratchets": [{
                "milestone_id": "ms-1",
                "ratchet": {
                    "id": "r-smoke",
                    "command": "echo",
                    "args": ["ok"],
                    "timeout_secs": 10
                },
                "rationale": "smoke check"
            }]
        })),
    )
    .await;
    assert_eq!(planned.status, StatusCode::OK, "{}", planned.text());
    let pj = planned.json();
    assert_eq!(pj["summary"]["status"], "awaiting_plan_approval");
    let prat_id = pj["proposed_ratchets"][0]["id"].as_str().unwrap().to_string();

    // Approve plan -> pauses pending ratchet approval.
    let approved_plan = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/plan/approve"),
        None,
        Some(json!({ "approved": true, "note": "plan ok" })),
    )
    .await;
    assert_eq!(approved_plan.status, StatusCode::OK, "{}", approved_plan.text());
    assert_eq!(approved_plan.json()["summary"]["status"], "paused");

    // Plain resume before ratchet approval -> 409 pending_ratchet_approval.
    let blocked = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/resume"),
        None,
        None,
    )
    .await;
    assert_eq!(blocked.status, StatusCode::CONFLICT, "{}", blocked.text());
    assert_eq!(blocked.json()["error"]["code"], "pending_ratchet_approval");

    // Approve ProposedRatchet -> transitions to approved & run resumes.
    let prat = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/ratchets/{prat_id}/approve"),
        None,
        Some(json!({ "approved": true, "note": "safe" })),
    )
    .await;
    assert_eq!(prat.status, StatusCode::OK, "{}", prat.text());
    assert_eq!(prat.json()["status"], "approved");

    // 2. Audit submission (token-gated) & finding adjudication.
    let run_rec = harness
        .core()
        .store()
        .get_orchestration_run(&run_id)
        .unwrap()
        .unwrap();
    let project = harness
        .core()
        .store()
        .get_project("proj-tw")
        .unwrap()
        .unwrap();
    let ms = harness
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-1")
        .unwrap()
        .unwrap();
    let int_wt = ms.worktree_path.clone().unwrap_or_else(|| repo.clone());

    let now = harness.core().now_utc_ts();
    harness
        .core()
        .store()
        .upsert_worker_run(swarmoo_core::WorkerRunRecord {
            id: "w-aud-l2".into(),
            project_id: "proj-tw".into(),
            task_id: "ms-1".into(),
            parent_run_id: None,
            attempt: 1,
            role: swarmoo_core::WorkerRunRole::SpecAuditor,
            engine: swarmoo_core::EngineKind::Codex,
            model: None,
            effort: None,
            cli_session_id: Some("sess-l2".into()),
            worktree_path: int_wt.clone(),
            branch: run_rec.branch.clone(),
            bundle_hash: "0".repeat(64),
            read_only: true,
            status: swarmoo_core::WorkerRunStatus::Running,
            exit_code: None,
            input_tokens: 0,
            output_tokens: 0,
            fallback_warning: None,
            error_summary: None,
            started_at: now,
            finished_at: None,
            orchestration_run_id: Some(run_id.clone()),
            milestone_id: Some("ms-1".into()),
            generation: Some(1),
        })
        .await
        .unwrap();

    let (l1_ok, _, _, _) =
        run_milestone_layer1(harness.core(), &run_rec, &project, &ms, &int_wt, None, &[])
            .await
            .unwrap();
    assert!(l1_ok);

    let tok_l2 = harness.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-aud-l2".into(),
        role: swarmoo_core::WorkerRunRole::SpecAuditor,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: Some("ms-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::SpecConformance),
        clean_profile_dir: Some(dir.path().join("clean-l2")),
    });

    // Missing token -> 403 untrusted_audit_origin.
    let no_tok = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/milestones/ms-1/audit"),
        None,
        Some(json!({
            "layer": "spec_conformance",
            "approved": true,
            "summary": "spoof"
        })),
    )
    .await;
    assert_eq!(no_tok.status, StatusCode::FORBIDDEN, "{}", no_tok.text());
    assert_eq!(no_tok.json()["error"]["code"], "untrusted_audit_origin");

    // Layer 1 submission via REST -> 403 untrusted_audit_origin even with token.
    let l1_spoof = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/milestones/ms-1/audit"),
        None,
        Some(&tok_l2),
        Some(json!({
            "layer": "deterministic_ratchet",
            "approved": true,
            "summary": "spoof l1"
        })),
    )
    .await;
    assert_eq!(l1_spoof.status, StatusCode::FORBIDDEN, "{}", l1_spoof.text());
    assert_eq!(l1_spoof.json()["error"]["code"], "untrusted_audit_origin");

    // Valid L2 auditor rejects with 1 blocker.
    let l2_rej = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/milestones/ms-1/audit"),
        None,
        Some(&tok_l2),
        Some(json!({
            "layer": "spec_conformance",
            "approved": false,
            "summary": "missing doc",
            "findings": [{
                "severity": "blocker",
                "file": "src/lib.rs",
                "line": 1,
                "rationale": "document public api"
            }]
        })),
    )
    .await;
    assert_eq!(l2_rej.status, StatusCode::OK, "{}", l2_rej.text());
    assert_eq!(l2_rej.json()["approved"], false);

    // Human adjudicates blocker -> drop.
    let adj = http_req(
        addr,
        Method::POST,
        &format!(
            "/api/v1/orchestrations/{run_id}/milestones/ms-1/findings/1/spec_conformance/0/adjudicate"
        ),
        None,
        Some(json!({ "adjudication": "drop", "note": "not required" })),
    )
    .await;
    assert_eq!(adj.status, StatusCode::OK, "{}", adj.text());
    assert_eq!(adj.json()["findings"][0]["adjudication"], "drop");

    // 3. Swarm Bus POST / GET (filter by channel & mention) / ACK.
    let m1 = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/bus"),
        None,
        Some(json!({
            "channel": "dev",
            "kind": "assign",
            "content": "handle parser",
            "mentions": ["worker-a"]
        })),
    )
    .await;
    assert_eq!(m1.status, StatusCode::OK, "{}", m1.text());
    let seq1 = m1.json()["seq"].as_u64().unwrap();

    let m2 = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/bus"),
        None,
        Some(json!({
            "channel": "general",
            "kind": "progress",
            "content": "other channel"
        })),
    )
    .await;
    assert_eq!(m2.status, StatusCode::OK, "{}", m2.text());

    let filtered = http_req(
        addr,
        Method::GET,
        &format!("/api/v1/orchestrations/{run_id}/bus?channel=dev&since_seq=0&limit=10&mention=worker-a"),
        None,
        None,
    )
    .await;
    assert_eq!(filtered.status, StatusCode::OK, "{}", filtered.text());
    let msgs = filtered.json();
    let msg_arr = msgs.as_array().unwrap();
    assert_eq!(msg_arr.len(), 1);
    assert_eq!(msg_arr[0]["seq"], seq1);

    let acked = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/bus/{seq1}/ack"),
        None,
        None,
    )
    .await;
    assert_eq!(acked.status, StatusCode::OK, "{}", acked.text());
    assert_eq!(acked.json()["acked_by"][0]["actor_id"], "human");

    harness.shutdown().await;
}

#[tokio::test]
async fn orchestration_worker_token_auth_error_mapping_and_api_md_parity() {
    use swarmoo_daemon::orchestrator::auth::WorkerTokenBinding;

    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let (harness, addr) = DaemonHarness::start_with_debug_api(
        dir.path().to_path_buf(),
        DebugApiConfig {
            port: 0,
            allow_cors: true,
            bearer_token: Some("api-secret".into()),
        },
    )
    .await;

    // 1. Bearer auth guards orchestration & goal endpoints (401).
    let unauth_list = http_req(addr, Method::GET, "/api/v1/orchestrations", None, None).await;
    assert_eq!(unauth_list.status, StatusCode::UNAUTHORIZED);
    let unauth_goal = http_req(addr, Method::POST, "/api/v1/goals", None, Some(json!({}))).await;
    assert_eq!(unauth_goal.status, StatusCode::UNAUTHORIZED);

    // CORS opt-in exposes X-Swarmoo-Worker-Token.
    let preflight = http_req(addr, Method::OPTIONS, "/api/v1/orchestrations", None, None).await;
    assert_eq!(preflight.status, StatusCode::NO_CONTENT);
    let allow_hdrs = preflight
        .headers
        .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        allow_hdrs.to_ascii_lowercase().contains("x-swarmoo-worker-token"),
        "missing X-Swarmoo-Worker-Token in Access-Control-Allow-Headers: {allow_hdrs}"
    );

    // Create project & user inbox item & task.
    let proj = http_req(
        addr,
        Method::POST,
        "/api/v1/projects",
        Some("api-secret"),
        Some(json!({
            "id": "proj-sec",
            "name": "Sec",
            "primary_repo_path": repo,
            "spawn_admin": false
        })),
    )
    .await;
    assert_eq!(proj.status, StatusCode::OK, "{}", proj.text());

    let inbox_item = http_req(
        addr,
        Method::POST,
        "/api/v1/inbox",
        Some("api-secret"),
        Some(json!({
            "scope": "user",
            "target_bot_id": null,
            "project_id": "proj-sec",
            "category": "decision",
            "payload_json": "{\"title\":\"Human decision\"}",
            "pow_evidence_json": null,
            "priority": 1
        })),
    )
    .await;
    assert_eq!(inbox_item.status, StatusCode::OK, "{}", inbox_item.text());
    let inbox_id = inbox_item.json()["id"].as_str().unwrap().to_string();

    let worker_tok = harness.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-sec-1".into(),
        role: swarmoo_core::WorkerRunRole::Implementer,
        read_only: false,
        run_id: None,
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: None,
    });

    // 2. X-Swarmoo-Worker-Token enforced on non-orchestration REST routes (User Inbox, Task adjudicate).
    let w_inbox = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{inbox_id}/resolve"),
        Some("api-secret"),
        Some(&worker_tok),
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(w_inbox.status, StatusCode::FORBIDDEN, "{}", w_inbox.text());
    assert_eq!(w_inbox.json()["error"]["code"], "forbidden_worker_action");

    let w_reopen = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{inbox_id}/reopen"),
        Some("api-secret"),
        Some(&worker_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(w_reopen.status, StatusCode::FORBIDDEN, "{}", w_reopen.text());
    assert_eq!(w_reopen.json()["error"]["code"], "forbidden_worker_action");

    let w_task_adj = http_req_with_worker_token(
        addr,
        Method::POST,
        "/api/v1/tasks/any-task/findings/1/0/adjudicate",
        Some("api-secret"),
        Some(&worker_tok),
        Some(json!({ "adjudication": "drop" })),
    )
    .await;
    assert_eq!(w_task_adj.status, StatusCode::FORBIDDEN, "{}", w_task_adj.text());
    assert_eq!(w_task_adj.json()["error"]["code"], "forbidden_worker_action");

    // Empty X-Swarmoo-Worker-Token header fails closed (403 untrusted_audit_origin), never falls back to Human.
    let empty_tok = http_req_with_worker_token(
        addr,
        Method::POST,
        &format!("/api/v1/inbox/{inbox_id}/resolve"),
        Some("api-secret"),
        Some(""),
        Some(json!({ "approved": true })),
    )
    .await;
    assert_eq!(empty_tok.status, StatusCode::FORBIDDEN, "{}", empty_tok.text());
    assert_eq!(empty_tok.json()["error"]["code"], "untrusted_audit_origin");

    // 3. Worker token enforced across human-only orchestration REST routes.
    let start_as_worker = http_req_with_worker_token(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        Some("api-secret"),
        Some(&worker_tok),
        Some(json!({
            "project_id": "proj-sec",
            "strategy": "teamwork",
            "objective": "Nested spawn attempt"
        })),
    )
    .await;
    assert_eq!(start_as_worker.status, StatusCode::FORBIDDEN);
    assert_eq!(start_as_worker.json()["error"]["code"], "forbidden_worker_action");

    let run = http_req(
        addr,
        Method::POST,
        "/api/v1/goals",
        Some("api-secret"),
        Some(json!({
            "project_id": "proj-sec",
            "objective": "Guarded goal",
            "criteria": [{ "kind": "clean_git_status" }]
        })),
    )
    .await;
    assert_eq!(run.status, StatusCode::OK, "{}", run.text());
    let run_id = run.json()["summary"]["id"].as_str().unwrap().to_string();

    for (path, body) in [
        (format!("/api/v1/orchestrations/{run_id}/pause"), json!({})),
        (format!("/api/v1/orchestrations/{run_id}/resume"), json!({})),
        (format!("/api/v1/orchestrations/{run_id}/cancel"), json!({})),
        (format!("/api/v1/orchestrations/{run_id}/rotate"), json!({})),
        (format!("/api/v1/orchestrations/{run_id}/plan/approve"), json!({ "approved": true })),
        (format!("/api/v1/orchestrations/{run_id}/ratchets/r-1/approve"), json!({ "approved": true })),
        (
            format!("/api/v1/orchestrations/{run_id}/milestones/ms-goal-1/findings/1/spec_conformance/0/adjudicate"),
            json!({ "adjudication": "drop" }),
        ),
    ] {
        let r = http_req_with_worker_token(
            addr,
            Method::POST,
            &path,
            Some("api-secret"),
            Some(&worker_tok),
            Some(body),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}: {}", r.text());
        assert_eq!(r.json()["error"]["code"], "forbidden_worker_action", "{path}");
    }

    // 4. Generic POST /api/v1/ipc returns HTTP 200 OK wrapping IpcResponse::Error and honors X-Swarmoo-Worker-Token.
    let ipc_worker = http_req_with_worker_token(
        addr,
        Method::POST,
        "/api/v1/ipc",
        Some("api-secret"),
        Some(&worker_tok),
        Some(json!({ "OrchestrationPause": { "run_id": run_id, "reason": null } })),
    )
    .await;
    assert_eq!(ipc_worker.status, StatusCode::OK, "{}", ipc_worker.text());
    assert_eq!(ipc_worker.json()["Error"]["code"], "forbidden_worker_action");

    let ipc_bad_tok = http_req_with_worker_token(
        addr,
        Method::POST,
        "/api/v1/ipc",
        Some("api-secret"),
        Some("bad-token"),
        Some(json!("Ping")),
    )
    .await;
    assert_eq!(ipc_bad_tok.status, StatusCode::OK, "{}", ipc_bad_tok.text());
    assert_eq!(ipc_bad_tok.json()["Error"]["code"], "untrusted_audit_origin");

    // 5. Domain error HTTP status mapping (400 / 404 / 409).
    let bad_explore = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        Some("api-secret"),
        Some(json!({
            "project_id": "proj-sec",
            "strategy": "boost",
            "objective": "Bad candidates",
            "config": { "explore_candidates": 9 }
        })),
    )
    .await;
    assert_eq!(bad_explore.status, StatusCode::BAD_REQUEST, "{}", bad_explore.text());
    assert_eq!(bad_explore.json()["error"]["code"], "invalid_explore_candidates");

    let bad_secret = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        Some("api-secret"),
        Some(json!({
            "project_id": "proj-sec",
            "strategy": "teamwork",
            "objective": "Use sk-1234567890abcdefghijklmnop"
        })),
    )
    .await;
    assert_eq!(bad_secret.status, StatusCode::BAD_REQUEST, "{}", bad_secret.text());
    assert_eq!(bad_secret.json()["error"]["code"], "secret_detected_in_input");

    let bad_budget = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        Some("api-secret"),
        Some(json!({
            "project_id": "proj-sec",
            "strategy": "teamwork",
            "objective": "Huge",
            "constraints": ["x".repeat(40_000)],
            "config": { "hot_memory_budget": 100 }
        })),
    )
    .await;
    assert_eq!(bad_budget.status, StatusCode::BAD_REQUEST, "{}", bad_budget.text());
    assert_eq!(bad_budget.json()["error"]["code"], "constraints_exceed_hot_budget");

    let missing_run = http_req(
        addr,
        Method::GET,
        "/api/v1/orchestrations/no-such-run",
        Some("api-secret"),
        None,
    )
    .await;
    assert_eq!(missing_run.status, StatusCode::NOT_FOUND);
    assert_eq!(missing_run.json()["error"]["code"], "not_found");

    let cancelled = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/cancel"),
        Some("api-secret"),
        None,
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK);
    let pause_cancelled = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/pause"),
        Some("api-secret"),
        None,
    )
    .await;
    assert_eq!(pause_cancelled.status, StatusCode::CONFLICT, "{}", pause_cancelled.text());
    assert_eq!(pause_cancelled.json()["error"]["code"], "invalid_state_transition");

    // 6. Live GET /api.md parity for all 17 new routes, headers, events, and error codes.
    let api_md = http_req(addr, Method::GET, "/api.md", None, None).await.text();
    for needle in [
        "X-Swarmoo-Worker-Token",
        "orchestration_run_id",
        "GET /api/v1/orchestrations",
        "POST /api/v1/orchestrations",
        "POST /api/v1/goals",
        "GET /api/v1/orchestrations/:run_id",
        "POST /api/v1/orchestrations/:run_id/pause",
        "POST /api/v1/orchestrations/:run_id/resume",
        "POST /api/v1/orchestrations/:run_id/cancel",
        "POST /api/v1/orchestrations/:run_id/rotate",
        "POST /api/v1/orchestrations/:run_id/plan",
        "POST /api/v1/orchestrations/:run_id/plan/approve",
        "POST /api/v1/orchestrations/:run_id/ratchets/:proposed_id/approve",
        "POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/audit",
        "POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/findings/:attempt/:layer/:idx/adjudicate",
        "GET /api/v1/orchestrations/:run_id/handoffs",
        "GET /api/v1/orchestrations/:run_id/bus",
        "POST /api/v1/orchestrations/:run_id/bus",
        "POST /api/v1/orchestrations/:run_id/bus/:seq/ack",
        "OrchestrationUpdated",
        "OrchestrationMilestoneUpdated",
        "OrchestrationGenerationRotated",
        "OrchestrationAuditRecorded",
        "SwarmBusMessageAdded",
        "untrusted_audit_origin",
        "forbidden_worker_action",
        "forbidden_security_downgrade",
        "goal_requires_completion_criterion",
        "pending_ratchet_approval",
        "managed_by_orchestration",
    ] {
        assert!(api_md.contains(needle), "docs/api.md missing {needle}");
    }

    harness.shutdown().await;
}

#[tokio::test]
async fn orchestration_swarm_start_payload_and_empty_tasks_rejection() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    let (harness, addr) =
        DaemonHarness::start_with_debug_api(dir.path().to_path_buf(), DebugApiConfig::disabled())
            .await;
    create_project(addr, "proj-swarm", "Swarm", &repo).await;

    let empty = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        None,
        Some(json!({
            "project_id": "proj-swarm",
            "strategy": "swarm",
            "objective": "Reject empty DAG",
            "swarm_tasks": []
        })),
    )
    .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST, "{}", empty.text());
    assert_eq!(empty.json()["error"]["code"], "invalid_input");

    let started = http_req(
        addr,
        Method::POST,
        "/api/v1/orchestrations",
        None,
        Some(json!({
            "project_id": "proj-swarm",
            "strategy": "swarm",
            "objective": "Split refactor",
            "swarm_tasks": [
                {
                    "local_task_id": "t1",
                    "title": "Refactor parser",
                    "deps": [],
                    "write_allowlist": ["src/a.rs"],
                    "lane": "fast"
                },
                {
                    "local_task_id": "t2",
                    "title": "Wire CLI",
                    "deps": ["t1"],
                    "write_allowlist": ["src/b.rs"],
                    "lane": "standard"
                }
            ]
        })),
    )
    .await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.text());
    let detail = started.json();
    let run_id = detail["summary"]["id"].as_str().unwrap().to_string();
    assert_eq!(detail["summary"]["strategy"], "swarm");
    assert_eq!(detail["summary"]["status"], "running");
    assert_eq!(detail["milestones"].as_array().unwrap().len(), 0);

    let tasks_resp = http_req(
        addr,
        Method::GET,
        "/api/v1/tasks?project_id=proj-swarm",
        None,
        None,
    )
    .await;
    assert_eq!(tasks_resp.status, StatusCode::OK, "{}", tasks_resp.text());
    let tasks_val = tasks_resp.json();
    let tasks = tasks_val.as_array().unwrap();
    let t1 = tasks
        .iter()
        .find(|t| t["local_task_id"] == "t1")
        .expect("t1 created");
    let t2 = tasks
        .iter()
        .find(|t| t["local_task_id"] == "t2")
        .expect("t2 created");
    assert_eq!(t1["orchestration_run_id"], run_id);
    assert_eq!(t1["status"], "pending");
    assert_eq!(t1["lane"], "fast");
    assert_eq!(t1["write_allowlist"], json!(["src/a.rs"]));
    assert_eq!(t2["orchestration_run_id"], run_id);
    assert_eq!(t2["status"], "blocked");
    assert_eq!(t2["lane"], "standard");
    assert_eq!(t2["write_allowlist"], json!(["src/b.rs"]));
    assert_eq!(t2["deps"], json!([format!("{run_id}:t1")]));

    let cancelled = http_req(
        addr,
        Method::POST,
        &format!("/api/v1/orchestrations/{run_id}/cancel"),
        None,
        None,
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    assert_eq!(cancelled.json()["summary"]["status"], "cancelled");

    harness.shutdown().await;
}
