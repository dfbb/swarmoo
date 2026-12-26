//! Shared HTTP/1.1 + unified binary WebSocket handlers for loopback/LAN and `TunnelOrigin`.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use swarmoo_core::{Bot, InboxItem, IpcEvent, IpcRequest, IpcResponse, RemoteStatus};
use swarmoo_tunnel::{
    TunnelHttpRequest, TunnelHttpResponse, TunnelOrigin, TunnelWsDecision, TunnelWsRequest,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use crate::engine::DaemonCore;
use crate::remote::auth::SessionAuth;
use crate::remote::protocol::{
    WS_TAG_PTY_INPUT, WS_TAG_PTY_OUTPUT, WS_TAG_PTY_SNAPSHOT, WsClientMsg, WsServerMsg,
};
use crate::remote::web_assets::serve_embedded_asset;

const MAX_JSON_BODY_BYTES: usize = 64 * 1024;
const MAX_LOGIN_BODY_BYTES: usize = 4 * 1024;

#[derive(Deserialize)]
struct LoginPayload {
    password: String,
}

#[derive(Deserialize)]
struct ResolvePayload {
    item_id: String,
    approved: bool,
    #[serde(default)]
    note: Option<String>,
}

pub(crate) struct RemoteHttpState {
    pub(crate) core: Arc<DaemonCore>,
    pub(crate) auth: Arc<SessionAuth>,
    pub(crate) shutdown_rx: watch::Receiver<bool>,
}

impl RemoteHttpState {
    fn unix_now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn is_secure_request(headers: &HeaderMap, via_tunnel: bool) -> bool {
        if via_tunnel {
            return true;
        }
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|p| p.eq_ignore_ascii_case("https"))
    }
}

pub(crate) struct DaemonTunnelOrigin {
    pub(crate) state: Arc<RemoteHttpState>,
}

impl TunnelOrigin for DaemonTunnelOrigin {
    fn handle_http(
        &self,
        req: TunnelHttpRequest,
    ) -> Pin<Box<dyn Future<Output = TunnelHttpResponse> + Send>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            handle_http_request(&state, req.method, req.uri, req.headers, req.body, true).await
        })
    }

    fn handle_websocket(
        &self,
        req: TunnelWsRequest,
    ) -> Pin<Box<dyn Future<Output = TunnelWsDecision> + Send>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let now = RemoteHttpState::unix_now_secs();
            if !state.auth.is_authorized(&req.headers, now) {
                return TunnelWsDecision::Reject(json_response(
                    StatusCode::UNAUTHORIZED,
                    r#"{"error":"unauthorized"}"#,
                ));
            }
            if req.uri.path() != "/ws" {
                return TunnelWsDecision::Reject(json_response(
                    StatusCode::NOT_FOUND,
                    r#"{"error":"not_found"}"#,
                ));
            }
            let expected_origin = format!("https://{}", req.public_hostname);
            let expected_origin_443 = format!("https://{}:443", req.public_hostname);
            let origin_ok = req
                .headers
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|o| {
                    o.eq_ignore_ascii_case(&expected_origin)
                        || o.eq_ignore_ascii_case(&expected_origin_443)
                });
            if !origin_ok {
                return TunnelWsDecision::Reject(json_response(
                    StatusCode::FORBIDDEN,
                    r#"{"error":"forbidden_origin"}"#,
                ));
            }
            let Some(ws_key) = validate_ws_key(&req.headers) else {
                return TunnelWsDecision::Reject(json_response(
                    StatusCode::BAD_REQUEST,
                    r#"{"error":"bad_websocket_headers"}"#,
                ));
            };
            let response = ws_101_response(&ws_key);
            TunnelWsDecision::Accept {
                response,
                on_upgraded: Box::new(move |stream| {
                    Box::pin(async move {
                        let ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
                        serve_ws_session(ws, Arc::clone(&state.core), state.shutdown_rx.clone())
                            .await;
                    })
                }),
            }
        })
    }
}

pub(crate) async fn run_http_server(
    listener: TcpListener,
    state: Arc<RemoteHttpState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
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
                let Ok((tcp, _)) = accepted else {
                    break;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let io = TokioIo::new(tcp);
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let state = Arc::clone(&state);
                        async move { Ok::<_, Infallible>(handle_hyper_request(state, req).await) }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(io, svc)
                        .with_upgrades()
                        .await;
                });
            }
        }
    }
}

async fn handle_hyper_request(
    state: Arc<RemoteHttpState>,
    mut req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    if req.method() == Method::GET && req.uri().path() == "/ws" {
        let now = RemoteHttpState::unix_now_secs();
        if !state.auth.is_authorized(req.headers(), now) {
            return into_hyper(json_response(
                StatusCode::UNAUTHORIZED,
                r#"{"error":"unauthorized"}"#,
            ));
        }
        let Some(ws_key) = validate_ws_key(req.headers()) else {
            return into_hyper(json_response(
                StatusCode::BAD_REQUEST,
                r#"{"error":"bad_websocket_headers"}"#,
            ));
        };
        let on_upgrade = hyper::upgrade::on(&mut req);
        let core = Arc::clone(&state.core);
        let shutdown_rx = state.shutdown_rx.clone();
        tokio::spawn(async move {
            if let Ok(upgraded) = on_upgrade.await {
                let ws =
                    WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None)
                        .await;
                serve_ws_session(ws, core, shutdown_rx).await;
            }
        });
        return into_hyper(ws_101_response(&ws_key));
    }

    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();
    let limit = if uri.path() == "/_remote/login" {
        MAX_LOGIN_BODY_BYTES
    } else {
        MAX_JSON_BODY_BYTES
    };
    let body = match Limited::new(req.into_body(), limit).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return into_hyper(json_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                r#"{"error":"payload_too_large"}"#,
            ));
        }
    };
    into_hyper(handle_http_request(&state, method, uri, headers, body, false).await)
}

async fn handle_http_request(
    state: &RemoteHttpState,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
    via_tunnel: bool,
) -> TunnelHttpResponse {
    let path = uri.path();
    let now = RemoteHttpState::unix_now_secs();

    if method == Method::POST && path == "/_remote/login" {
        let Ok(payload) = serde_json::from_slice::<LoginPayload>(&body) else {
            return json_response(StatusCode::BAD_REQUEST, r#"{"error":"invalid_json"}"#);
        };
        if !state.auth.verify_password(&payload.password) {
            return json_response(StatusCode::UNAUTHORIZED, r#"{"error":"unauthorized"}"#);
        }
        let secure = RemoteHttpState::is_secure_request(&headers, via_tunnel);
        let cookie = state.auth.issue_cookie(now, secure);
        let mut resp = json_response(StatusCode::OK, r#"{"ok":true}"#);
        if let Ok(hv) = HeaderValue::from_str(&cookie) {
            resp.headers.insert(header::SET_COOKIE, hv);
        }
        return resp;
    }

    if method == Method::POST && path == "/_remote/logout" {
        let mut resp = json_response(StatusCode::OK, r#"{"ok":true}"#);
        if let Ok(hv) = HeaderValue::from_str(&state.auth.clear_cookie()) {
            resp.headers.insert(header::SET_COOKIE, hv);
        }
        return resp;
    }

    if path == "/ws" || path.starts_with("/_remote/") {
        if !state.auth.is_authorized(&headers, now) {
            return json_response(StatusCode::UNAUTHORIZED, r#"{"error":"unauthorized"}"#);
        }
        return match (method, path) {
            (Method::GET, "/_remote/status") => {
                let status: RemoteStatus = state.core.remote().status();
                json_response(
                    StatusCode::OK,
                    serde_json::to_string(&status).unwrap_or_else(|_| "{}".into()),
                )
            }
            (Method::GET, "/_remote/bots") => {
                let bots = fetch_bots(&state.core).await;
                json_response(
                    StatusCode::OK,
                    serde_json::to_string(&bots).unwrap_or_else(|_| "[]".into()),
                )
            }
            (Method::GET, "/_remote/inbox") => {
                let items = fetch_user_inbox(&state.core).await;
                json_response(
                    StatusCode::OK,
                    serde_json::to_string(&items).unwrap_or_else(|_| "[]".into()),
                )
            }
            (Method::POST, "/_remote/inbox/resolve") => {
                let Ok(payload) = serde_json::from_slice::<ResolvePayload>(&body) else {
                    return json_response(StatusCode::BAD_REQUEST, r#"{"error":"invalid_json"}"#);
                };
                match state
                    .core
                    .handle_request(IpcRequest::InboxResolve {
                        item_id: payload.item_id,
                        approved: payload.approved,
                        note: payload.note,
                    })
                    .await
                {
                    IpcResponse::Ok(v) => json_response(StatusCode::OK, v.to_string()),
                    IpcResponse::Error { message, .. } => json_response(
                        StatusCode::BAD_REQUEST,
                        serde_json::json!({ "error": message }).to_string(),
                    ),
                    _ => json_response(StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"internal"}"#),
                }
            }
            _ => json_response(StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
        };
    }

    if method == Method::GET || method == Method::HEAD {
        let accept_gzip = headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|enc| enc.contains("gzip"));
        if let Some(asset) = serve_embedded_asset(path, accept_gzip) {
            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(asset.content_type),
            );
            resp_headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
            if asset.is_gzip {
                resp_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                resp_headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
            }
            let body_bytes = if method == Method::HEAD {
                Bytes::new()
            } else {
                Bytes::from(asset.body)
            };
            return TunnelHttpResponse::new(StatusCode::OK, resp_headers, body_bytes);
        }
    }

    json_response(StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#)
}

async fn serve_ws_session<S>(
    ws: WebSocketStream<S>,
    core: Arc<DaemonCore>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sink, mut stream) = ws.split();
    let mut events = core.subscribe_events();
    let mut attached_bot: Option<String> = None;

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
            ev_res = events.recv() => {
                match ev_res {
                    Ok(IpcEvent::PtyOutput { bot_id, data, .. }) => {
                        if attached_bot.as_deref() == Some(bot_id.as_str()) {
                            let mut frame = Vec::with_capacity(1 + data.len());
                            frame.push(WS_TAG_PTY_OUTPUT);
                            frame.extend_from_slice(&data);
                            if sink.send(Message::Binary(frame.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Ok(IpcEvent::BotStateChanged { bot_id, state }) => {
                        let msg = WsServerMsg::BotState { bot_id, state };
                        if send_json(&mut sink, &msg).await.is_err() {
                            break;
                        }
                    }
                    Ok(IpcEvent::InboxUpdated { item_id, scope }) if scope == "user" => {
                        let items = fetch_user_inbox(&core).await;
                        let msg = WsServerMsg::InboxUpdated { item_id, scope, items };
                        if send_json(&mut sink, &msg).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = stream.next() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Binary(bin) => {
                        if bin.first() == Some(&WS_TAG_PTY_INPUT)
                            && let Some(ref bot_id) = attached_bot
                        {
                            let _ = core
                                .handle_request(IpcRequest::PtyInput {
                                    bot_id: bot_id.clone(),
                                    bytes: bin[1..].to_vec(),
                                })
                                .await;
                        }
                    }
                    Message::Text(txt) => {
                        let parsed: Result<WsClientMsg, _> = serde_json::from_str(&txt);
                        match parsed {
                            Ok(WsClientMsg::ListBots) => {
                                let bots = fetch_bots(&core).await;
                                if send_json(&mut sink, &WsServerMsg::Bots { bots }).await.is_err() {
                                    break;
                                }
                            }
                            Ok(WsClientMsg::PtyAttach { bot_id, cols, rows }) => {
                                attached_bot = Some(bot_id.clone());
                                if send_json(
                                    &mut sink,
                                    &WsServerMsg::PtyAttached {
                                        bot_id: bot_id.clone(),
                                        cols,
                                        rows,
                                    },
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                                if let Some(IpcEvent::PtySnapshot { vt_replay, .. }) =
                                    core.pty_snapshot_event(&bot_id, cols, rows)
                                {
                                    let mut frame = Vec::with_capacity(1 + vt_replay.len());
                                    frame.push(WS_TAG_PTY_SNAPSHOT);
                                    frame.extend_from_slice(&vt_replay);
                                    if sink.send(Message::Binary(frame.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Ok(WsClientMsg::PtyResize { bot_id, cols, rows }) => {
                                let _ = core
                                    .handle_request(IpcRequest::PtyResize { bot_id, cols, rows })
                                    .await;
                            }
                            Ok(WsClientMsg::PtyInput { bot_id, text }) => {
                                let _ = core
                                    .handle_request(IpcRequest::PtyInput {
                                        bot_id,
                                        bytes: text.into_bytes(),
                                    })
                                    .await;
                            }
                            Ok(WsClientMsg::InboxList) => {
                                let items = fetch_user_inbox(&core).await;
                                if send_json(&mut sink, &WsServerMsg::InboxItems { items })
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(WsClientMsg::InboxResolve {
                                item_id,
                                approved,
                                note,
                            }) => {
                                match core
                                    .handle_request(IpcRequest::InboxResolve {
                                        item_id: item_id.clone(),
                                        approved,
                                        note,
                                    })
                                    .await
                                {
                                    IpcResponse::Ok(_) => {
                                        let _ = send_json(
                                            &mut sink,
                                            &WsServerMsg::InboxResolved { item_id, approved },
                                        )
                                        .await;
                                    }
                                    IpcResponse::Error { message, .. } => {
                                        let _ =
                                            send_json(&mut sink, &WsServerMsg::Error { message })
                                                .await;
                                    }
                                    _ => {}
                                }
                            }
                            Err(err) => {
                                let _ = send_json(
                                    &mut sink,
                                    &WsServerMsg::Error {
                                        message: format!("invalid message: {err}"),
                                    },
                                )
                                .await;
                            }
                        }
                    }
                    Message::Ping(p) => {
                        if sink.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = sink.send(Message::Close(None)).await;
}

async fn send_json<S>(
    sink: &mut futures_util::stream::SplitSink<WebSocketStream<S>, Message>,
    msg: &WsServerMsg,
) -> Result<(), tokio_tungstenite::tungstenite::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let txt = serde_json::to_string(msg).unwrap_or_else(|_| r#"{"type":"error","message":"encode"}"#.into());
    sink.send(Message::Text(txt.into())).await
}

async fn fetch_bots(core: &Arc<DaemonCore>) -> Vec<Bot> {
    match core.handle_request(IpcRequest::GetSnapshot).await {
        IpcResponse::Ok(v) => v
            .get("bots")
            .cloned()
            .and_then(|b| serde_json::from_value(b).ok())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

async fn fetch_user_inbox(core: &Arc<DaemonCore>) -> Vec<InboxItem> {
    match core
        .handle_request(IpcRequest::InboxList {
            scope: "user".into(),
            project_id: None,
            bot_id: None,
        })
        .await
    {
        IpcResponse::Ok(v) => serde_json::from_value(v).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn validate_ws_key(headers: &HeaderMap) -> Option<String> {
    let ver_ok = headers
        .get("sec-websocket-version")
        .and_then(|v| v.to_str().ok())
        == Some("13");
    if !ver_ok {
        return None;
    }
    headers
        .get("sec-websocket-key")
        .and_then(|v| v.to_str().ok())
        .filter(|k| !k.is_empty())
        .map(str::to_string)
}

fn ws_101_response(ws_key: &str) -> TunnelHttpResponse {
    let accept = derive_accept_key(ws_key.as_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(hv) = HeaderValue::from_str(&accept) {
        headers.insert("sec-websocket-accept", hv);
    }
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    TunnelHttpResponse::new(StatusCode::SWITCHING_PROTOCOLS, headers, Bytes::new())
}

fn json_response(status: StatusCode, body: impl Into<String>) -> TunnelHttpResponse {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    TunnelHttpResponse::new(status, headers, Bytes::from(body.into()))
}

fn into_hyper(resp: TunnelHttpResponse) -> Response<Full<Bytes>> {
    let mut builder = Response::builder().status(resp.status);
    if let Some(hdrs) = builder.headers_mut() {
        *hdrs = resp.headers;
    }
    builder
        .body(Full::new(resp.body))
        .expect("valid HTTP response")
}
