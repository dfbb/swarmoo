//! Local loopback-only HTTP/1.1 debugging and automation API (`127.0.0.1:7788`).
//!
//! Exposes every GUI/daemon operation as clean semantic REST endpoints, a universal
//! `POST /api/v1/ipc` pass-through, live VT terminal inspection/input/wait controls,
//! SSE + cursor-polled event streams, and embedded self-discovery at `GET /api.md`.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use swarmoo_core::{
    AssetLayer, AuditLayer, BotRole, BotSpawnSpec, BotState, BudgetTopUp, CapabilityBinding,
    CapabilityKind, ConfigPatch, EngineKind, FindingAdjudication, IpcEvent, IpcRequest,
    IpcResponse, InboxNew, JrpgTheme, ModelSlot, OrchestrationRunStatus, OrchestrationStartSpec,
    OrchestrationStrategyInput, PlanProposal, PowEvidence, ProjectSpec, RatchetSpec, ReviewFinding,
    RiskLane, SafetyMode, SkillBindingEntry, SwarmBusKind, TaskExecutionMode, TaskSpec, TaskStatus,
    VersionPin, WorkerRunStatus,
};
use swarmoo_vt::{KeyAction, KeyCode, KeyInput, Mods, Terminal};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};

use crate::core::DaemonCore;
use crate::worker_runner::WorkerLogProjector;

pub const DEFAULT_DEBUG_API_PORT: u16 = 7788;
const MAX_BODY_BYTES: usize = 512 * 1024;
const API_DOC_MD: &str = include_str!("../../../docs/api.md");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugApiConfig {
    /// Port on `127.0.0.1` (`0` disables the debug API server).
    pub port: u16,
    /// When true, emits `Access-Control-Allow-Origin: *` and handles `OPTIONS` preflight.
    pub allow_cors: bool,
    /// Optional Bearer token required for `/api/v1/*` routes.
    pub bearer_token: Option<String>,
}

impl Default for DebugApiConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DebugApiConfig {
    pub fn disabled() -> Self {
        Self {
            port: 0,
            allow_cors: false,
            bearer_token: None,
        }
    }

    pub fn from_env() -> Self {
        let port = std::env::var("SWARMOO_DEBUG_API_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(DEFAULT_DEBUG_API_PORT);
        let allow_cors = std::env::var("SWARMOO_DEBUG_API_CORS")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        let bearer_token = std::env::var("SWARMOO_DEBUG_API_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        Self {
            port,
            allow_cors,
            bearer_token,
        }
    }
}

pub(crate) struct DebugApiState {
    pub(crate) core: Arc<DaemonCore>,
    pub(crate) config: DebugApiConfig,
    pub(crate) bound_port: u16,
    pub(crate) shutdown_rx: watch::Receiver<bool>,
}

pub async fn bind_debug_api_listener(port: u16) -> std::io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

pub async fn run_debug_api_server(
    listener: TcpListener,
    core: Arc<DaemonCore>,
    config: DebugApiConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let bound_port = listener.local_addr().map(|a| a.port()).unwrap_or(config.port);
    let state = Arc::new(DebugApiState {
        core,
        config,
        bound_port,
        shutdown_rx: shutdown_rx.clone(),
    });
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    continue;
                };
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    serve_connection(stream, st).await;
                });
            }
        }
    }
}

async fn serve_connection(stream: tokio::net::TcpStream, state: Arc<DebugApiState>) {
    // Peek request line to detect SSE streaming route cleanly without hyper body streaming complexity.
    let mut peek_buf = [0u8; 512];
    if let Ok(n) = stream.peek(&mut peek_buf).await {
        let head = String::from_utf8_lossy(&peek_buf[..n]);
        if head.starts_with("GET /api/v1/events/stream") {
            serve_sse_stream(stream, state).await;
            return;
        }
    }

    let io = TokioIo::new(stream);
    let st = Arc::clone(&state);
    let service = service_fn(move |req: Request<Incoming>| {
        let st = Arc::clone(&st);
        async move {
            let (parts, body) = req.into_parts();
            let limited = Limited::new(body, MAX_BODY_BYTES);
            let bytes = match limited.collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    return Ok::<_, Infallible>(with_cors(
                        err_response(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            "payload_too_large",
                            "request body exceeds 512 KiB",
                        ),
                        st.config.allow_cors,
                    ));
                }
            };
            let resp = handle_request(&st, parts.method, parts.uri, parts.headers, bytes).await;
            Ok::<_, Infallible>(with_cors(resp, st.config.allow_cors))
        }
    });
    let _ = http1::Builder::new().serve_connection(io, service).await;
}

async fn serve_sse_stream(mut stream: tokio::net::TcpStream, state: Arc<DebugApiState>) {
    // Consume HTTP request headers.
    let mut req_buf = vec![0u8; 4096];
    let mut read_total = 0usize;
    loop {
        match tokio::io::AsyncReadExt::read(&mut stream, &mut req_buf[read_total..]).await {
            Ok(0) => return,
            Ok(n) => {
                read_total += n;
                if req_buf[..read_total].windows(4).any(|w| w == b"\r\n\r\n")
                    || read_total >= req_buf.len()
                {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let req_text = String::from_utf8_lossy(&req_buf[..read_total]);
    if let Some(expected) = state.config.bearer_token.as_deref() {
        let auth_ok = req_text.lines().any(|line| {
            let Some((k, v)) = line.split_once(':') else {
                return false;
            };
            if !k.trim().eq_ignore_ascii_case("authorization") {
                return false;
            }
            let Some(tok) = v.trim().strip_prefix("Bearer ") else {
                return false;
            };
            bool::from(tok.as_bytes().ct_eq(expected.as_bytes()))
        });
        if !auth_ok {
            let body = r#"{"error":{"code":"unauthorized","message":"bad token"}}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return;
        }
    }

    let cors_hdr = if state.config.allow_cors {
        "Access-Control-Allow-Origin: *\r\n"
    } else {
        ""
    };
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n{cors_hdr}\r\n"
    );
    if stream.write_all(headers.as_bytes()).await.is_err() {
        return;
    }

    let mut rx = state.core.subscribe_events();
    let mut shutdown_rx = state.shutdown_rx.clone();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = heartbeat.tick() => {
                if stream.write_all(b": keepalive\n\n").await.is_err() {
                    break;
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(line) = serde_json::to_string(&event) {
                            let frame = format!("data: {line}\n\n");
                            if stream.write_all(frame.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

fn with_cors(mut resp: Response<Full<Bytes>>, allow_cors: bool) -> Response<Full<Bytes>> {
    if allow_cors {
        let headers = resp.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, DELETE, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Authorization, X-Swarmoo-Worker-Token"),
        );
    }
    resp
}

fn check_auth(config: &DebugApiConfig, headers: &HeaderMap) -> bool {
    let Some(expected) = config.bearer_token.as_deref() else {
        return true;
    };
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|tok| bool::from(tok.as_bytes().ct_eq(expected.as_bytes())))
}

async fn handle_request(
    state: &DebugApiState,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Full<Bytes>> {
    if method == Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Full::new(Bytes::new()))
            .unwrap();
    }

    let path = uri.path();
    if method == Method::GET && path == "/api.md" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
            .body(Full::new(Bytes::from_static(API_DOC_MD.as_bytes())))
            .unwrap();
    }

    if !check_auth(&state.config, &headers) {
        return err_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing or invalid Bearer token",
        );
    }

    let worker_token = match extract_worker_token(&headers) {
        Ok(tok) => tok,
        Err(resp) => return resp,
    };

    let query = parse_query(uri.query().unwrap_or(""));
    let segs: Vec<&str> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();

    match (method.clone(), segs.as_slice()) {
        // 1. Health & Snapshot
        (Method::GET, ["api", "v1", "health"]) => json_ok(&json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "debug_api_port": state.bound_port,
            "pid": std::process::id(),
        })),
        (Method::GET, ["api", "v1", "snapshot"]) => {
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::GetSnapshot, worker_token.as_deref()).await)
        }

        // 2. Universal IPC + Events
        (Method::POST, ["api", "v1", "ipc"]) => {
            let req: IpcRequest = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let resp = state.core.handle_request_with_token(req, worker_token.as_deref()).await;
            json_ok(&resp)
        }
        (Method::GET, ["api", "v1", "events"]) => {
            let since = query
                .get("since")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let limit = query
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(1, 512);
            let (latest_seq, events) = state.core.events_since(since, limit);
            json_ok(&json!({
                "latest_seq": latest_seq,
                "events": events,
            }))
        }

        // 3. Projects & Templates
        (Method::GET, ["api", "v1", "projects"]) => {
            match state.core.handle_request_with_token(IpcRequest::GetSnapshot, worker_token.as_deref()).await {
                IpcResponse::Snapshot(snap) => json_ok(&snap.projects),
                other => ipc_to_http(other),
            }
        }
        (Method::POST, ["api", "v1", "projects"]) => {
            let input: ProjectUpsertInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ProjectUpsert(input.into_spec()), worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "projects", "batch"]) => {
            let input: ProjectBatchInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let specs = input
                .projects
                .into_iter()
                .map(ProjectUpsertInput::into_spec)
                .collect();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ProjectBatchUpsert(specs), worker_token.as_deref())
                    .await,
            )
        }
        (Method::DELETE, ["api", "v1", "projects", project_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::ProjectDelete {
                    project_id: percent_decode(project_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::POST, ["api", "v1", "projects", project_id, "template", "export"]) => {
            let input: DestInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TemplateExport {
                        project_id: percent_decode(project_id),
                        dest: input.dest,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "templates", "import"]) => {
            let input: TemplateImportInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TemplateImport {
                        src: input.src,
                        repo_path: input.repo_path,
                    }, worker_token.as_deref())
                    .await,
            )
        }

        // 4. Bots & Terminal Control
        (Method::GET, ["api", "v1", "bots"]) => {
            match state.core.handle_request_with_token(IpcRequest::GetSnapshot, worker_token.as_deref()).await {
                IpcResponse::Snapshot(snap) => {
                    let pid = query.get("project_id").map(String::as_str);
                    let bots: Vec<_> = snap
                        .bots
                        .into_iter()
                        .filter(|b| pid.is_none_or(|p| b.project_id == p))
                        .collect();
                    json_ok(&bots)
                }
                other => ipc_to_http(other),
            }
        }
        (Method::POST, ["api", "v1", "bots"]) => {
            let input: BotSpawnInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let spec = BotSpawnSpec {
                id: input.id,
                project_id: input.project_id,
                nickname: input.nickname,
                avatar_id: input.avatar_id,
                engine: input.engine,
                role: input.role,
                model_slot: input
                    .model_slot
                    .unwrap_or_else(|| input.role.default_model_slot()),
                safety_mode: input.safety_mode,
                account_profile: input.account_profile,
                mcp_enabled: input.mcp_enabled,
                bare_profile: input
                    .bare_profile
                    .unwrap_or_else(|| input.role.default_bare_profile()),
                worktree_slug: input.worktree_slug,
                branch: input.branch,
            };
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::BotSpawn(spec), worker_token.as_deref()).await)
        }
        (Method::POST, ["api", "v1", "bots", bot_id, "restart"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::BotRestart {
                    bot_id: percent_decode(bot_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::POST, ["api", "v1", "bots", bot_id, "teardown"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::BotTeardown {
                    bot_id: percent_decode(bot_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::DELETE, ["api", "v1", "bots", bot_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::BotDelete {
                    bot_id: percent_decode(bot_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::GET, ["api", "v1", "bots", bot_id, "terminal"]) => {
            let bot_id = percent_decode(bot_id);
            let tail = query
                .get("tail")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(1, 1000);
            let format = query.get("format").map(String::as_str).unwrap_or("json");
            match state.core.read_bot_terminal(&bot_id, tail) {
                Ok(view) => match format {
                    "text" => Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                        .body(Full::new(Bytes::from(view.lines.join("\n"))))
                        .unwrap(),
                    "ansi" => Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                        .body(Full::new(Bytes::from(view.ansi_replay)))
                        .unwrap(),
                    "lines" => json_ok(&json!({
                        "bot_id": view.bot_id,
                        "nickname": view.nickname,
                        "engine": view.engine,
                        "state": view.state,
                        "running": view.running,
                        "lines": view.lines,
                    })),
                    _ => json_ok(&view),
                },
                Err((code, msg)) => err_response(code_to_status(&code), &code, &msg),
            }
        }
        (Method::POST, ["api", "v1", "bots", bot_id, "input"]) => {
            let bot_id = percent_decode(bot_id);
            let input: BotInputPayload = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mut total_sent = 0usize;
            let mut bytes = Vec::new();
            let mut used_bracketed_paste = false;
            if let Some(b64) = &input.raw_base64 {
                match base64::engine::general_purpose::STANDARD.decode(b64) {
                    Ok(decoded) => bytes.extend_from_slice(&decoded),
                    Err(e) => {
                        return err_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_base64",
                            &format!("raw_base64 decode error: {e}"),
                        );
                    }
                }
            }
            if let Some(text) = &input.text {
                let (encoded, bracketed) = state.core.encode_bot_paste(&bot_id, text);
                used_bracketed_paste = bracketed;
                bytes.extend_from_slice(&encoded);
            }
            let text_len = input.text.as_deref().map_or(0, str::len);
            if input.enter {
                // Flush preceding text in MAX_CANON-safe chunks and wait for TUI paste-burst
                // settling before sending Enter so CLIs like Codex don't swallow `\r`.
                if !bytes.is_empty() {
                    let pending = std::mem::take(&mut bytes);
                    for (idx, chunk) in pending.chunks(512).enumerate() {
                        if idx > 0 {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        let resp = state
                            .core
                            .handle_request_with_token(IpcRequest::PtyInput {
                                bot_id: bot_id.clone(),
                                bytes: chunk.to_vec(),
                            }, worker_token.as_deref())
                            .await;
                        if let IpcResponse::Error { code, message } = resp {
                            return err_response(code_to_status(&code), &code, &message);
                        }
                        total_sent += chunk.len();
                    }
                    let delay = if used_bracketed_paste || text_len > 32 {
                        swarmoo_cli_adapter::SUBMIT_DELAY
                    } else {
                        Duration::from_millis(80)
                    };
                    tokio::time::sleep(delay).await;
                }
                bytes.push(b'\r');
            }
            for key_name in &input.keys {
                let Some(ki) = parse_named_key(key_name) else {
                    return err_response(
                        StatusCode::BAD_REQUEST,
                        "unknown_key",
                        &format!("unsupported key name: {key_name}"),
                    );
                };
                let encoded = state.core.encode_bot_key(&bot_id, ki);
                if !bytes.is_empty() {
                    let pending = std::mem::take(&mut bytes);
                    for (idx, chunk) in pending.chunks(512).enumerate() {
                        if idx > 0 {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        let resp = state
                            .core
                            .handle_request_with_token(IpcRequest::PtyInput {
                                bot_id: bot_id.clone(),
                                bytes: chunk.to_vec(),
                            }, worker_token.as_deref())
                            .await;
                        if let IpcResponse::Error { code, message } = resp {
                            return err_response(code_to_status(&code), &code, &message);
                        }
                        total_sent += chunk.len();
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                bytes.extend_from_slice(&encoded);
            }
            if bytes.is_empty() {
                return json_ok(&json!({ "ok": true, "sent_bytes": total_sent }));
            }
            let mut last_msg = String::new();
            for (idx, chunk) in bytes.chunks(512).enumerate() {
                if idx > 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                match state
                    .core
                    .handle_request_with_token(IpcRequest::PtyInput {
                        bot_id: bot_id.clone(),
                        bytes: chunk.to_vec(),
                    }, worker_token.as_deref())
                    .await
                {
                    IpcResponse::Ack { message } => {
                        total_sent += chunk.len();
                        last_msg = message;
                    }
                    other => return ipc_to_http(other),
                }
            }
            json_ok(&json!({ "ok": true, "sent_bytes": total_sent, "message": last_msg }))
        }
        (Method::POST, ["api", "v1", "bots", bot_id, "resize"]) => {
            let input: ResizeInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::PtyResize {
                        bot_id: percent_decode(bot_id),
                        cols: input.cols,
                        rows: input.rows,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "bots", bot_id, "wait"]) => {
            let bot_id = percent_decode(bot_id);
            let input: WaitInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            handle_bot_wait(state, &bot_id, input, worker_token.as_deref()).await
        }

        // 5. Project Chat
        (Method::GET, ["api", "v1", "chat"]) => {
            let Some(project_id) = query.get("project_id").cloned() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "missing_param",
                    "query param project_id is required",
                );
            };
            let channel_id = query
                .get("channel_id")
                .cloned()
                .unwrap_or_else(|| "main".into());
            let limit = query
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(50)
                .clamp(1, 500);
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ChatList {
                        project_id,
                        channel_id,
                        limit,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "chat"]) => {
            let input: ChatPostInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ChatPost {
                        project_id: input.project_id,
                        channel_id: input.channel_id,
                        sender_id: input.sender_id,
                        content: input.content,
                    }, worker_token.as_deref())
                    .await,
            )
        }

        // 6. Inbox
        (Method::GET, ["api", "v1", "inbox"]) => {
            let scope = query
                .get("scope")
                .cloned()
                .unwrap_or_else(|| "user".into());
            let project_id = query.get("project_id").cloned();
            let bot_id = query.get("bot_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::InboxList {
                        scope,
                        project_id,
                        bot_id,
                        status: None,
                        limit: None,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "inbox"]) => {
            let input: InboxNew = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::InboxSend(input), worker_token.as_deref()).await)
        }
        (Method::POST, ["api", "v1", "inbox", item_id, "resolve"]) => {
            let input: ResolveInboxInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let merged_note = match (
                input.choice.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                input.note.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                (Some(c), Some(n)) => Some(format!("choice: {c} — {n}")),
                (Some(c), None) => Some(format!("choice: {c}")),
                (None, Some(n)) => Some(n.to_string()),
                (None, None) => None,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::InboxResolve {
                        item_id: percent_decode(item_id),
                        approved: input.approved,
                        note: merged_note,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "inbox", item_id, "reopen"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::InboxReopen {
                    item_id: percent_decode(item_id),
                }, worker_token.as_deref())
                .await,
        ),

        // 7. Kanban Tasks, PoW, Structured Review, Adjudication & Ratchets
        (Method::GET, ["api", "v1", "tasks"]) => {
            let project_id = query.get("project_id").cloned();
            let status = match query.get("status") {
                Some(s) => match parse_enum_query::<TaskStatus>(s, "status") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let lane = match query.get("lane") {
                Some(s) => match parse_enum_query::<RiskLane>(s, "lane") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let task_id = query.get("task_id").cloned();
            let limit = query.get("limit").and_then(|s| s.parse::<usize>().ok());
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TaskList {
                        project_id,
                        status,
                        lane,
                        task_id,
                        limit,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "tasks"]) => {
            let input: TaskUpsertInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let spec = TaskSpec {
                id: input.id,
                project_id: input.project_id,
                swarm_id: input.swarm_id,
                title: input.title,
                description: input.description,
                deps: input.deps,
                lane: input.lane,
                execution_mode: input.execution_mode,
                scope: input.scope,
                write_allowlist: input.write_allowlist,
                scenarios: input.scenarios,
                prompt_override: input.prompt_override,
                skill_ops: input.skill_ops,
                ratchets: input.ratchets,
                spec_key: input.spec_key,
                race_engines: input.race_engines,
                assignee_bot_id: input.assignee_bot_id,
                actor_id: input.actor_id.map(|raw| {
                    if raw.trim().eq_ignore_ascii_case("human") {
                        "untrusted-http-actor".into()
                    } else {
                        raw
                    }
                }),
                branch: input.branch,
                status: input.status,
            };
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::TaskUpsert(spec), worker_token.as_deref()).await)
        }
        (Method::POST, ["api", "v1", "tasks", task_id, "cancel"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::TaskCancel {
                    task_id: percent_decode(task_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::DELETE, ["api", "v1", "tasks", task_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::TaskDelete {
                    task_id: percent_decode(task_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::POST, ["api", "v1", "tasks", task_id, "pow"]) => {
            let pow: PowEvidence = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TaskSubmitPow {
                        task_id: percent_decode(task_id),
                        pow,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "tasks", task_id, "review"]) => {
            let input: ReviewVerdictInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TaskReviewSubmit {
                        task_id: percent_decode(task_id),
                        reviewer_id: input.reviewer_id,
                        winner_candidate: input.winner_candidate,
                        summary: input.summary,
                        findings: input.findings,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (
            Method::POST,
            ["api", "v1", "tasks", task_id, "findings", round_str, idx_str, "adjudicate"],
        ) => {
            let Ok(round) = round_str.parse::<u32>() else {
                return err_response(StatusCode::BAD_REQUEST, "invalid_input", "invalid round");
            };
            let Ok(finding_index) = idx_str.parse::<usize>() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "invalid finding index",
                );
            };
            let input: AdjudicateFindingInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::TaskAdjudicateFinding {
                        task_id: percent_decode(task_id),
                        round,
                        finding_index,
                        adjudication: input.adjudication,
                        note: input.note,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "tasks", task_id, "ratchets", "run"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::TaskRunRatchets {
                    task_id: percent_decode(task_id),
                }, worker_token.as_deref())
                .await,
        ),

        // 7b. Headless Worker Runs & Scope Leases
        (Method::GET, ["api", "v1", "workers"]) => {
            let project_id = query.get("project_id").cloned();
            let task_id = query.get("task_id").cloned();
            let orchestration_run_id = query.get("orchestration_run_id").cloned();
            let status = match query.get("status") {
                Some(s) => match parse_enum_query::<WorkerRunStatus>(s, "status") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let limit = query.get("limit").and_then(|s| s.parse::<usize>().ok());
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::WorkerRunList {
                            project_id,
                            task_id,
                            orchestration_run_id,
                            status,
                            limit,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "workers", run_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::WorkerRunGet {
                    run_id: percent_decode(run_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::GET, ["api", "v1", "workers", run_id, "terminal"]) => {
            let run_id = percent_decode(run_id);
            let format = query.get("format").map(String::as_str).unwrap_or("json");
            let tail = query
                .get("tail")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(1, 1000);
            handle_worker_terminal(state, &run_id, format, tail)
        }
        (Method::POST, ["api", "v1", "workers", run_id, "cancel"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::WorkerRunCancel {
                    run_id: percent_decode(run_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::GET, ["api", "v1", "leases"]) => {
            let project_id = query.get("project_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ScopeLeaseList { project_id }, worker_token.as_deref())
                    .await,
            )
        }

        // 7c. Unified Capability Library (static subroutes before :kind/:id)
        (Method::GET, ["api", "v1", "capabilities"]) => {
            let kind = match query.get("kind") {
                Some(s) => match parse_enum_query::<CapabilityKind>(s, "kind") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let project_id = query.get("project_id").cloned();
            let q = query.get("q").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityList {
                        kind,
                        project_id,
                        query: q,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "capabilities", "bindings"]) => {
            let project_id = query.get("project_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityBindingList { project_id }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "capabilities", "bindings"]) => {
            let binding: CapabilityBinding = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityBindingUpsert(binding), worker_token.as_deref())
                    .await,
            )
        }
        (Method::DELETE, ["api", "v1", "capabilities", "bindings", binding_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(IpcRequest::CapabilityBindingDelete {
                    binding_id: percent_decode(binding_id),
                }, worker_token.as_deref())
                .await,
        ),
        (Method::POST, ["api", "v1", "capabilities", "preview"]) => {
            let input: CapabilityPreviewInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityPreview {
                        project_id: input.project_id,
                        role: input.role,
                        bot_id: input.bot_id,
                        task_spec: input.task_spec.map(Box::new),
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "capabilities", "skills", "import"]) => {
            let input: SkillImportInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::SkillImportDir {
                        src_dir: input.src_dir,
                        layer: input.layer,
                        project_id: input.project_id,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "capabilities", "skills", skill_id, "trust"]) => {
            let input: SkillTrustInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::SkillSetScriptTrust {
                        skill_id: percent_decode(skill_id),
                        layer: input.layer,
                        project_id: input.project_id,
                        trusted: input.trusted,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "capabilities", "skills", skill_id, "read"]) => {
            let input: SkillReadInput = if body.is_empty() {
                SkillReadInput::default()
            } else {
                match parse_json(&body) {
                    Ok(v) => v,
                    Err(r) => return r,
                }
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::SkillRead {
                        skill_id: percent_decode(skill_id),
                        subpath: input.subpath,
                        project_id: input.project_id,
                        caller_id: input.caller_id,
                        bundle_hash: input.bundle_hash,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "capabilities", kind_str, id]) => {
            let kind = match parse_enum_query::<CapabilityKind>(kind_str, "kind") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let project_id = query.get("project_id").cloned();
            let version = match query.get("version").map(String::as_str) {
                None | Some("") | Some("latest") => VersionPin::Latest,
                Some(raw) => match raw.trim_start_matches(['@', 'v', 'V']).parse::<u32>() {
                    Ok(v) if v >= 1 => VersionPin::Pinned(v),
                    _ => {
                        return err_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_input",
                            &format!("invalid version param: {raw}"),
                        );
                    }
                },
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityGet {
                        kind,
                        id: percent_decode(id),
                        project_id,
                        version,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::PUT, ["api", "v1", "capabilities", kind_str, id]) => {
            let kind = match parse_enum_query::<CapabilityKind>(kind_str, "kind") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let input: CapabilitySaveInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilitySave {
                        kind,
                        id: percent_decode(id),
                        layer: input.layer,
                        project_id: input.project_id,
                        content: input.content,
                        note: input.note,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::DELETE, ["api", "v1", "capabilities", kind_str, id]) => {
            let kind = match parse_enum_query::<CapabilityKind>(kind_str, "kind") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let layer_raw = query.get("layer").map(String::as_str).unwrap_or("global");
            let layer = match parse_enum_query::<AssetLayer>(layer_raw, "layer") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let project_id = query.get("project_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityDeleteOverride {
                        kind,
                        id: percent_decode(id),
                        layer,
                        project_id,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "capabilities", kind_str, id, "versions"]) => {
            let kind = match parse_enum_query::<CapabilityKind>(kind_str, "kind") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let layer_raw = query.get("layer").map(String::as_str).unwrap_or("global");
            let layer = match parse_enum_query::<AssetLayer>(layer_raw, "layer") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let project_id = query.get("project_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityVersions {
                        kind,
                        id: percent_decode(id),
                        layer,
                        project_id,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "capabilities", kind_str, id, "rollback"]) => {
            let kind = match parse_enum_query::<CapabilityKind>(kind_str, "kind") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let input: CapabilityRollbackInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::CapabilityRollback {
                        kind,
                        id: percent_decode(id),
                        layer: input.layer,
                        project_id: input.project_id,
                        target_version: input.target_version,
                    }, worker_token.as_deref())
                    .await,
            )
        }

        // 8. Blackboard
        (Method::GET, ["api", "v1", "blackboard"]) => {
            let Some(namespace) = query.get("namespace").cloned() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "missing_param",
                    "query param namespace is required",
                );
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::BbList { namespace }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "blackboard", "get"]) => {
            let (Some(namespace), Some(key)) =
                (query.get("namespace").cloned(), query.get("key").cloned())
            else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "missing_param",
                    "query params namespace and key are required",
                );
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::BbGet { namespace, key }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "blackboard", "set"]) => {
            let input: BbCasSetInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::BbCasSet {
                        namespace: input.namespace,
                        key: input.key,
                        expected_version: input.expected_version,
                        value_json: input.value_json,
                        updated_by: input.updated_by,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "blackboard", "search"]) => {
            let (Some(project_id), Some(q)) =
                (query.get("project_id").cloned(), query.get("q").cloned())
            else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "missing_param",
                    "query params project_id and q are required",
                );
            };
            let tier = query.get("tier").cloned();
            let limit = query
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::BbSearch {
                        project_id,
                        query: q,
                        tier,
                        limit,
                    }, worker_token.as_deref())
                    .await,
            )
        }

        // 9. Config, Quota, Sleepytoken, Remote & Built-in LLM (legacy /api/v1/prompts* removed -> 404)
        (Method::GET, ["api", "v1", "config"]) => {
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::ConfigGet, worker_token.as_deref()).await)
        }
        (Method::POST, ["api", "v1", "config"]) => {
            let patch: ConfigPatch = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::ConfigUpdate(patch), worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "llm", "test"]) => {
            let input: LlmTestInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            match state.core.test_custom_llm(&input.prompt).await {
                Ok(reply) => json_ok(&json!({ "ok": true, "reply": reply })),
                Err((code, msg)) => err_response(code_to_status(&code), &code, &msg),
            }
        }
        (Method::GET, ["api", "v1", "quota"]) => {
            match state.core.handle_request_with_token(IpcRequest::GetSnapshot, worker_token.as_deref()).await {
                IpcResponse::Snapshot(snap) => json_ok(&snap.quota),
                other => ipc_to_http(other),
            }
        }
        (Method::POST, ["api", "v1", "quota", "probe"]) => {
            ipc_to_http(state.core.handle_request_with_token(IpcRequest::QuotaProbeNow, worker_token.as_deref()).await)
        }
        (Method::POST, ["api", "v1", "sleepytoken", "tick"]) => {
            let input: ProjectIdInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::SleepytokenTick {
                        project_id: input.project_id,
                    }, worker_token.as_deref())
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "remote", "toggle"]) => {
            let input: RemoteToggleInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(IpcRequest::RemoteToggle {
                        enabled: input.enabled,
                        password: input.password,
                    }, worker_token.as_deref())
                    .await,
            )
        }

        // 10. Orchestration Runs & Goal Alias
        (Method::GET, ["api", "v1", "orchestrations"]) => {
            let project_id = query.get("project_id").cloned();
            let strategy = match query.get("strategy") {
                Some(s) => match parse_enum_query::<OrchestrationStrategyInput>(s, "strategy") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let status = match query.get("status") {
                Some(s) => match parse_enum_query::<OrchestrationRunStatus>(s, "status") {
                    Ok(v) => Some(v),
                    Err(r) => return r,
                },
                None => None,
            };
            let limit = match parse_optional_query_num::<usize>(&query, "limit") {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationList {
                            project_id,
                            strategy,
                            status,
                            limit,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations"]) => {
            let spec: OrchestrationStartSpec = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationStart(spec),
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "goals"]) => {
            let mut val: Value = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let Some(obj) = val.as_object_mut() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    "goal request body must be a JSON object",
                );
            };
            obj.insert("strategy".into(), Value::String("goal".into()));
            let spec: OrchestrationStartSpec = match serde_json::from_value(val) {
                Ok(v) => v,
                Err(e) => {
                    return err_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_json",
                        &format!("JSON parse error: {e}"),
                    );
                }
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationStart(spec),
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "orchestrations", run_id]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(
                    IpcRequest::OrchestrationGet {
                        run_id: percent_decode(run_id),
                    },
                    worker_token.as_deref(),
                )
                .await,
        ),
        (Method::POST, ["api", "v1", "orchestrations", run_id, "pause"]) => {
            let input: OptionalReasonInput = match parse_optional_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationPause {
                            run_id: percent_decode(run_id),
                            reason: input.reason,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "resume"]) => {
            let input: OrchestrationResumeInput = match parse_optional_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationResume {
                            run_id: percent_decode(run_id),
                            steering_note: input.steering_note,
                            add_constraints: input.add_constraints,
                            budget_top_up: input.budget_top_up,
                            retry_milestone_id: input.retry_milestone_id,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "cancel"]) => ipc_to_http(
            state
                .core
                .handle_request_with_token(
                    IpcRequest::OrchestrationCancel {
                        run_id: percent_decode(run_id),
                    },
                    worker_token.as_deref(),
                )
                .await,
        ),
        (Method::POST, ["api", "v1", "orchestrations", run_id, "rotate"]) => {
            let input: OptionalReasonInput = match parse_optional_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationRotate {
                            run_id: percent_decode(run_id),
                            reason: input.reason,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "orchestrations", run_id, "handoffs"]) => {
            let generation = match parse_optional_query_num::<u32>(&query, "generation") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let handoff_id = query.get("handoff_id").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationHandoffGet {
                            run_id: percent_decode(run_id),
                            generation,
                            handoff_id,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "plan"]) => {
            let proposal: PlanProposal = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationProposePlan {
                            run_id: percent_decode(run_id),
                            proposal,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "plan", "approve"]) => {
            let input: OrchestrationApproveInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationApprovePlan {
                            run_id: percent_decode(run_id),
                            approved: input.approved,
                            note: input.note,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (
            Method::POST,
            ["api", "v1", "orchestrations", run_id, "ratchets", proposed_id, "approve"],
        ) => {
            let input: OrchestrationApproveInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationApproveRatchet {
                            run_id: percent_decode(run_id),
                            proposed_ratchet_id: percent_decode(proposed_id),
                            approved: input.approved,
                            note: input.note,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (
            Method::POST,
            ["api", "v1", "orchestrations", run_id, "milestones", milestone_scope, "audit"],
        ) => {
            let input: OrchestrationAuditInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationAuditSubmit {
                            run_id: percent_decode(run_id),
                            milestone_scope: percent_decode(milestone_scope),
                            layer: input.layer,
                            approved: input.approved,
                            summary: input.summary,
                            findings: input.findings,
                            winner_candidate: input.winner_candidate,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (
            Method::POST,
            [
                "api",
                "v1",
                "orchestrations",
                run_id,
                "milestones",
                milestone_scope,
                "findings",
                attempt_str,
                layer_str,
                idx_str,
                "adjudicate",
            ],
        ) => {
            let Ok(audit_attempt) = attempt_str.parse::<u32>() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "invalid audit attempt",
                );
            };
            let layer = match parse_enum_query::<AuditLayer>(layer_str, "layer") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let Ok(finding_index) = idx_str.parse::<usize>() else {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "invalid finding index",
                );
            };
            let input: AdjudicateFindingInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::OrchestrationAdjudicateFinding {
                            run_id: percent_decode(run_id),
                            milestone_scope: percent_decode(milestone_scope),
                            audit_attempt,
                            layer,
                            finding_index,
                            adjudication: input.adjudication,
                            note: input.note,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::GET, ["api", "v1", "orchestrations", run_id, "bus"]) => {
            let channel = query.get("channel").cloned();
            let since_seq = match parse_optional_query_num::<u64>(&query, "since_seq") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let limit = match parse_optional_query_num::<usize>(&query, "limit") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mention_target = query.get("mention").cloned();
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::SwarmBusRead {
                            run_id: percent_decode(run_id),
                            channel,
                            since_seq,
                            limit,
                            mention_target,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "bus"]) => {
            let input: SwarmBusPostInput = match parse_json(&body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::SwarmBusPost {
                            run_id: percent_decode(run_id),
                            channel: input.channel,
                            kind: input.kind,
                            content: input.content,
                            mentions: input.mentions,
                            reply_to_seq: input.reply_to_seq,
                            requires_ack: input.requires_ack,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }
        (Method::POST, ["api", "v1", "orchestrations", run_id, "bus", seq_str, "ack"]) => {
            let Ok(seq) = seq_str.parse::<u64>() else {
                return err_response(StatusCode::BAD_REQUEST, "invalid_input", "invalid seq");
            };
            ipc_to_http(
                state
                    .core
                    .handle_request_with_token(
                        IpcRequest::SwarmBusAck {
                            run_id: percent_decode(run_id),
                            seq,
                        },
                        worker_token.as_deref(),
                    )
                    .await,
            )
        }

        _ => err_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("no route for {} {path} (see GET /api.md)", method.as_str()),
        ),
    }
}

async fn handle_bot_wait(
    state: &DebugApiState,
    bot_id: &str,
    input: WaitInput,
    worker_token: Option<&str>,
) -> Response<Full<Bytes>> {
    let start = Instant::now();
    let timeout = Duration::from_millis(input.timeout_ms.clamp(100, 300_000));
    let poll = Duration::from_millis(input.poll_ms.clamp(50, 2_000));
    let channel_id = input.channel_id.unwrap_or_else(|| "main".into());

    loop {
        let view = match state.core.read_bot_terminal(bot_id, 100) {
            Ok(v) => v,
            Err((code, msg)) => return err_response(code_to_status(&code), &code, &msg),
        };
        let tail_text = view.lines.join("\n");

        let state_ok = input.state_in.is_empty() || input.state_in.contains(&view.state);
        let contains_ok = input
            .contains_text
            .as_deref()
            .is_none_or(|needle| tail_text.contains(needle));
        let not_contains_ok = input
            .not_contains_text
            .as_deref()
            .is_none_or(|needle| !tail_text.contains(needle));

        let mut new_chat = Vec::new();
        let chat_ok = if let Some(after_id) = input.chat_after_id.as_deref() {
            let pid = input.project_id.clone().or_else(|| {
                state
                    .core
                    .store()
                    .get_bot(bot_id)
                    .ok()
                    .flatten()
                    .map(|b| b.project_id)
            });
            if let Some(pid) = pid
                && let IpcResponse::ChatMessages(msgs) = state
                    .core
                    .handle_request_with_token(IpcRequest::ChatList {
                        project_id: pid,
                        channel_id: channel_id.clone(),
                        limit: 200,
                    }, worker_token)
                    .await
                && let Some(pos) = msgs.iter().position(|m| m.id == after_id)
            {
                new_chat = msgs[pos + 1..].to_vec();
            }
            !new_chat.is_empty()
        } else {
            true
        };

        let matched = state_ok && contains_ok && not_contains_ok && chat_ok;
        if matched || start.elapsed() >= timeout {
            return json_ok(&json!({
                "matched": matched,
                "elapsed_ms": start.elapsed().as_millis() as u64,
                "bot_state": view.state,
                "running": view.running,
                "terminal_tail": tail_text,
                "new_chat_messages": new_chat,
            }));
        }
        tokio::time::sleep(poll).await;
    }
}

fn parse_named_key(name: &str) -> Option<KeyInput> {
    let trimmed = name.trim();
    if let Some(rest) = trimmed
        .strip_prefix("Ctrl+")
        .or_else(|| trimmed.strip_prefix("ctrl+"))
        .or_else(|| trimmed.strip_prefix("CTRL+"))
    {
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if chars.next().is_none() {
            return Some(KeyInput {
                action: KeyAction::Press,
                key: KeyCode::Char(ch.to_ascii_lowercase()),
                mods: Mods(Mods::CTRL),
                utf8: String::new(),
            });
        }
        return None;
    }
    if let Some(rest) = trimmed
        .strip_prefix("Alt+")
        .or_else(|| trimmed.strip_prefix("alt+"))
    {
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if chars.next().is_none() {
            return Some(KeyInput {
                action: KeyAction::Press,
                key: KeyCode::Char(ch),
                mods: Mods(Mods::ALT),
                utf8: ch.to_string(),
            });
        }
        return None;
    }
    let key = match trimmed.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "escape" | "esc" => KeyCode::Escape,
        "up" | "arrowup" => KeyCode::Up,
        "down" | "arrowdown" => KeyCode::Down,
        "left" | "arrowleft" => KeyCode::Left,
        "right" | "arrowright" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "delete" | "del" => KeyCode::Delete,
        "space" => KeyCode::Char(' '),
        _ => {
            let mut chars = trimmed.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(ch)
        }
    };
    let utf8 = match key {
        KeyCode::Char(c) => c.to_string(),
        _ => String::new(),
    };
    Some(KeyInput {
        action: KeyAction::Press,
        key,
        mods: Mods::default(),
        utf8,
    })
}

fn ipc_to_http(resp: IpcResponse) -> Response<Full<Bytes>> {
    match resp {
        IpcResponse::Error { code, message } => {
            err_response(code_to_status(&code), &code, &message)
        }
        IpcResponse::CasConflict {
            current_version,
            current_value_json,
        } => Response::builder()
            .status(StatusCode::CONFLICT)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(
                json!({
                    "error": {
                        "code": "cas_conflict",
                        "message": "expected_version mismatch",
                        "current_version": current_version,
                        "current_value_json": current_value_json,
                    }
                })
                .to_string(),
            )))
            .unwrap(),
        IpcResponse::Ack { message } => json_ok(&json!({ "ok": true, "message": message })),
        IpcResponse::Snapshot(s) => json_ok(&s),
        IpcResponse::Config(c) => json_ok(&c),
        IpcResponse::Project(p) => json_ok(&p),
        IpcResponse::Bot(b) => json_ok(&b),
        IpcResponse::ChatMessage(m) => json_ok(&m),
        IpcResponse::ChatMessages(ms) => json_ok(&ms),
        IpcResponse::InboxItem(i) => json_ok(&i),
        IpcResponse::InboxItems(is) => json_ok(&is),
        IpcResponse::BlackboardEntry(e) => json_ok(&e),
        IpcResponse::BlackboardEntries(es) => json_ok(&es),
        IpcResponse::SearchHits(h) => json_ok(&h),
        IpcResponse::Task(t) => json_ok(&t),
        IpcResponse::ShimVerdict {
            allow,
            extra_args,
            reason,
        } => json_ok(&json!({ "allow": allow, "extra_args": extra_args, "reason": reason })),
        IpcResponse::Quota(q) => json_ok(&q),
        IpcResponse::Sleepytoken(s) => json_ok(&s),
        IpcResponse::PathResult { path } => json_ok(&json!({ "path": path })),
        IpcResponse::BackupResult { backup } => json_ok(&json!({ "backup": backup })),
        IpcResponse::RemoteStatus(r) => json_ok(&r),
        other => json_ok(&other.to_payload_json()),
    }
}

fn parse_enum_query<T: serde::de::DeserializeOwned>(
    raw: &str,
    field: &str,
) -> Result<T, Response<Full<Bytes>>> {
    serde_json::from_value(Value::String(raw.to_string())).map_err(|_| {
        err_response(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            &format!("invalid {field} value: {raw}"),
        )
    })
}

fn handle_worker_terminal(
    state: &DebugApiState,
    run_id: &str,
    format: &str,
    tail: usize,
) -> Response<Full<Bytes>> {
    let snapshot = if let Some(IpcEvent::WorkerSnapshot {
        run_id,
        task_id,
        cols,
        rows,
        vt_replay,
    }) = state.core.worker_snapshot_event(run_id)
    {
        Some((run_id, task_id, cols, rows, vt_replay))
    } else {
        let log_path = state.core.paths().worker_logs_dir().join(format!("{run_id}.jsonl"));
        if let Ok(raw) = std::fs::read_to_string(&log_path) {
            let run = state.core.store().get_worker_run(run_id).ok().flatten();
            let engine = run
                .as_ref()
                .map(|r| r.engine)
                .unwrap_or(EngineKind::ClaudeCode);
            let task_id = run.map(|r| r.task_id).unwrap_or_default();
            let mut proj = WorkerLogProjector::new(run_id, task_id.clone(), 120, 36, 10_000);
            for line in raw.lines() {
                for ev in swarmoo_cli_adapter::parse_stream_json_line(engine, line) {
                    let _ = proj.project_event(&ev);
                }
            }
            if let IpcEvent::WorkerSnapshot {
                run_id,
                task_id,
                cols,
                rows,
                vt_replay,
            } = proj.snapshot_event()
            {
                Some((run_id, task_id, cols, rows, vt_replay))
            } else {
                None
            }
        } else {
            None
        }
    };

    let Some((run_id, task_id, cols, rows, vt_replay)) = snapshot else {
        return err_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("worker terminal not found: {run_id}"),
        );
    };
    let mut term = Terminal::new(cols, rows, 10_000);
    term.feed(&vt_replay);
    let screen = term.format_plain_active_screen();
    let lines = term.format_plain_tail(tail);
    let ansi_replay = String::from_utf8_lossy(&vt_replay).into_owned();

    match format {
        "text" => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Full::new(Bytes::from(lines.join("\n"))))
            .unwrap(),
        "ansi" => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Full::new(Bytes::from(ansi_replay)))
            .unwrap(),
        "lines" => json_ok(&json!({
            "run_id": run_id,
            "task_id": task_id,
            "lines": lines,
        })),
        _ => json_ok(&json!({
            "run_id": run_id,
            "task_id": task_id,
            "cols": cols,
            "rows": rows,
            "screen": screen,
            "lines": lines,
            "ansi_replay": ansi_replay,
        })),
    }
}

fn extract_worker_token(headers: &HeaderMap) -> Result<Option<String>, Response<Full<Bytes>>> {
    let Some(val) = headers.get("x-swarmoo-worker-token") else {
        return Ok(None);
    };
    let s = val.to_str().map_err(|_| {
        err_response(
            StatusCode::FORBIDDEN,
            "untrusted_audit_origin",
            "invalid X-Swarmoo-Worker-Token header encoding",
        )
    })?;
    Ok(Some(s.trim().to_string()))
}

fn code_to_status(code: &str) -> StatusCode {
    match code {
        "not_found" => StatusCode::NOT_FOUND,
        "untrusted_ratchet_origin"
        | "untrusted_audit_origin"
        | "forbidden_worker_action"
        | "forbidden_security_downgrade" => StatusCode::FORBIDDEN,
        "invalid_request"
        | "bad_request"
        | "invalid_input"
        | "invalid_slot"
        | "pow_invalid"
        | "review_evidence_missing"
        | "invalid_dag_cycle"
        | "unknown_dependency"
        | "invalid_write_allowlist"
        | "spec_required_for_full_lane"
        | "race_requires_git_repo_with_head"
        | "invalid_blocker_finding"
        | "invalid_rejection_without_blocker"
        | "invalid_composition_depth"
        | "goal_requires_completion_criterion"
        | "invalid_explore_candidates"
        | "explore_requires_git_repo_with_head"
        | "orchestration_requires_git_repo_with_head"
        | "constraints_exceed_hot_budget"
        | "secret_detected_in_input"
        | "invalid_skill_dir"
        | "path_traversal"
        | "invalid_json" => StatusCode::BAD_REQUEST,
        "unauthorized" => StatusCode::UNAUTHORIZED,
        "conflict"
        | "cas_conflict"
        | "allowlist_violation"
        | "merge_conflict"
        | "session_stopped"
        | "invalid_state_transition"
        | "immutable_completed_milestone"
        | "handoff_validation_failed"
        | "lease_conflict"
        | "pending_ratchet_approval"
        | "managed_by_orchestration" => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn parse_optional_json<T: Default + serde::de::DeserializeOwned>(
    body: &[u8],
) -> Result<T, Response<Full<Bytes>>> {
    if body.is_empty() || body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    parse_json(body)
}

fn parse_optional_query_num<T: std::str::FromStr>(
    query: &std::collections::HashMap<String, String>,
    field: &str,
) -> Result<Option<T>, Response<Full<Bytes>>> {
    let Some(raw) = query.get(field) else {
        return Ok(None);
    };
    raw.parse::<T>().map(Some).map_err(|_| {
        err_response(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            &format!("invalid {field} value: {raw}"),
        )
    })
}

fn parse_json<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response<Full<Bytes>>> {
    serde_json::from_slice(body).map_err(|e| {
        err_response(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("JSON parse error: {e}"),
        )
    })
}

fn json_ok<T: Serialize>(value: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap()
}

fn err_response(status: StatusCode, code: &str, message: &str) -> Response<Full<Bytes>> {
    let body = json!({ "error": { "code": code, "message": message } }).to_string();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap()
}

fn parse_query(q: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex, 16)
                {
                    out.push(val);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// --- Request DTOs with ergonomic defaults ---

#[derive(Deserialize)]
struct ProjectUpsertInput {
    #[serde(default)]
    id: Option<String>,
    name: String,
    primary_repo_path: PathBuf,
    #[serde(default)]
    readonly_repos: Vec<PathBuf>,
    #[serde(default = "default_safety_mode")]
    safety_mode: SafetyMode,
    #[serde(default = "default_jrpg_theme")]
    jrpg_theme: JrpgTheme,
    #[serde(default)]
    template_source: Option<String>,
    #[serde(default)]
    config_json: Option<Value>,
    #[serde(default)]
    spawn_admin: bool,
}

impl ProjectUpsertInput {
    fn into_spec(self) -> ProjectSpec {
        ProjectSpec {
            id: self.id,
            name: self.name,
            primary_repo_path: self.primary_repo_path,
            readonly_repos: self.readonly_repos,
            safety_mode: self.safety_mode,
            jrpg_theme: self.jrpg_theme,
            template_source: self.template_source,
            config_json: self.config_json,
            spawn_admin: self.spawn_admin,
        }
    }
}

#[derive(Deserialize)]
struct ProjectBatchInput {
    projects: Vec<ProjectUpsertInput>,
}

fn default_safety_mode() -> SafetyMode {
    SafetyMode::Tiered
}

fn default_jrpg_theme() -> JrpgTheme {
    JrpgTheme::Office
}

#[derive(Deserialize)]
struct BotSpawnInput {
    #[serde(default)]
    id: Option<String>,
    project_id: String,
    #[serde(default)]
    nickname: Option<String>,
    #[serde(default)]
    avatar_id: Option<String>,
    engine: EngineKind,
    #[serde(default = "default_bot_role")]
    role: BotRole,
    #[serde(default)]
    model_slot: Option<ModelSlot>,
    #[serde(default)]
    safety_mode: Option<SafetyMode>,
    #[serde(default)]
    account_profile: Option<String>,
    #[serde(default = "default_true")]
    mcp_enabled: bool,
    #[serde(default)]
    bare_profile: Option<bool>,
    #[serde(default)]
    worktree_slug: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

fn default_bot_role() -> BotRole {
    BotRole::Worker
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct BotInputPayload {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    enter: bool,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    raw_base64: Option<String>,
}

#[derive(Deserialize)]
struct ResizeInput {
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
struct WaitInput {
    #[serde(default)]
    state_in: Vec<BotState>,
    #[serde(default)]
    contains_text: Option<String>,
    #[serde(default)]
    not_contains_text: Option<String>,
    #[serde(default)]
    chat_after_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default = "default_wait_timeout_ms")]
    timeout_ms: u64,
    #[serde(default = "default_wait_poll_ms")]
    poll_ms: u64,
}

fn default_wait_timeout_ms() -> u64 {
    30_000
}

fn default_wait_poll_ms() -> u64 {
    250
}

#[derive(Deserialize)]
struct ChatPostInput {
    project_id: String,
    #[serde(default = "default_main_channel")]
    channel_id: String,
    #[serde(default = "default_human_sender", alias = "sender_bot_id", alias = "sender")]
    sender_id: String,
    content: String,
}

fn default_main_channel() -> String {
    "main".into()
}

fn default_human_sender() -> String {
    "human".into()
}

#[derive(Deserialize)]
struct ResolveInboxInput {
    approved: bool,
    #[serde(default)]
    choice: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct TaskUpsertInput {
    #[serde(default)]
    id: Option<String>,
    project_id: String,
    #[serde(default)]
    swarm_id: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    deps: Vec<String>,
    #[serde(default)]
    lane: RiskLane,
    #[serde(default)]
    execution_mode: TaskExecutionMode,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    write_allowlist: Vec<String>,
    #[serde(default)]
    scenarios: Vec<String>,
    #[serde(default)]
    prompt_override: Option<String>,
    #[serde(default)]
    skill_ops: Vec<SkillBindingEntry>,
    #[serde(default)]
    ratchets: Vec<RatchetSpec>,
    #[serde(default)]
    spec_key: Option<String>,
    #[serde(default)]
    race_engines: Vec<EngineKind>,
    #[serde(default)]
    assignee_bot_id: Option<String>,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    status: Option<TaskStatus>,
}

#[derive(Deserialize)]
struct ReviewVerdictInput {
    #[serde(default)]
    reviewer_id: Option<String>,
    #[serde(default)]
    winner_candidate: Option<String>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    findings: Vec<ReviewFinding>,
}

#[derive(Deserialize)]
struct AdjudicateFindingInput {
    adjudication: FindingAdjudication,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct CapabilitySaveInput {
    layer: AssetLayer,
    #[serde(default)]
    project_id: Option<String>,
    content: String,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct CapabilityRollbackInput {
    layer: AssetLayer,
    #[serde(default)]
    project_id: Option<String>,
    target_version: u32,
}

#[derive(Deserialize)]
struct SkillImportInput {
    src_dir: PathBuf,
    layer: AssetLayer,
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Deserialize)]
struct SkillTrustInput {
    layer: AssetLayer,
    #[serde(default)]
    project_id: Option<String>,
    trusted: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SkillReadInput {
    subpath: Option<String>,
    project_id: Option<String>,
    caller_id: Option<String>,
    bundle_hash: Option<String>,
}

#[derive(Deserialize)]
struct CapabilityPreviewInput {
    project_id: String,
    role: BotRole,
    #[serde(default)]
    bot_id: Option<String>,
    #[serde(default)]
    task_spec: Option<TaskSpec>,
}

#[derive(Deserialize)]
struct BbCasSetInput {
    namespace: String,
    key: String,
    expected_version: u64,
    value_json: String,
    #[serde(default = "default_human_sender")]
    updated_by: String,
}

#[derive(Deserialize)]
struct DestInput {
    dest: PathBuf,
}

#[derive(Deserialize)]
struct TemplateImportInput {
    src: PathBuf,
    repo_path: PathBuf,
}

#[derive(Deserialize)]
struct ProjectIdInput {
    project_id: String,
}

#[derive(Deserialize)]
struct RemoteToggleInput {
    enabled: bool,
    #[serde(default)]
    password: Option<String>,
}

#[derive(Deserialize)]
struct LlmTestInput {
    prompt: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OptionalReasonInput {
    reason: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OrchestrationResumeInput {
    steering_note: Option<String>,
    add_constraints: Vec<String>,
    budget_top_up: Option<BudgetTopUp>,
    retry_milestone_id: Option<String>,
}

#[derive(Deserialize)]
struct OrchestrationApproveInput {
    approved: bool,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Deserialize)]
struct OrchestrationAuditInput {
    layer: AuditLayer,
    approved: bool,
    summary: String,
    #[serde(default)]
    findings: Vec<ReviewFinding>,
    #[serde(default)]
    winner_candidate: Option<String>,
}

#[derive(Deserialize)]
struct SwarmBusPostInput {
    #[serde(default)]
    channel: Option<String>,
    kind: SwarmBusKind,
    content: String,
    #[serde(default)]
    mentions: Vec<String>,
    #[serde(default)]
    reply_to_seq: Option<u64>,
    #[serde(default)]
    requires_ack: Option<bool>,
}
