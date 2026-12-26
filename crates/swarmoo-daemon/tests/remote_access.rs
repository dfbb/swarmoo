//! Seam 1 integration tests for opt-in Remote Access (`RemoteActor`, pure-Rust CF Quick Tunnel
//! via deterministic `TunnelBackend`, cookie auth, unified binary WS PTY + Inbox drawer, and
//! pre-gzipped embedded web assets served cleanly from `CWD=/`).

use std::future::Future;
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use flate2::read::GzDecoder;
use futures_util::{SinkExt, StreamExt};
use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Empty, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use swarmoo_core::{
    BotRole, BotSpawnSpec, EngineKind, IpcRequest, IpcResponse, JrpgTheme, ModelSlot, ProjectSpec,
    RemoteStatus, SafetyMode, SwarmooPaths,
};
use swarmoo_pty::PtyOutputMsg;
use swarmoo_daemon::remote::{
    RemoteActor, WS_TAG_PTY_INPUT, WS_TAG_PTY_OUTPUT, WS_TAG_PTY_SNAPSHOT, WsServerMsg,
};
use swarmoo_daemon::{DaemonCore, DaemonDeps, DaemonOptions, ScriptedPtyBackend};
use swarmoo_quota::OsProbeEnv;
use swarmoo_tunnel::capnp_wire::{
    ConnectionDetails, ConnectionResponse, METHOD_REGISTER_CONNECTION,
    METHOD_UNREGISTER_CONNECTION, REGISTRATION_SERVER_INTERFACE_ID, RpcMessage,
    decode_rpc_message, encode_bootstrap_return, encode_empty_return,
    encode_register_connection_return, read_framed_message, write_framed_message,
};
use swarmoo_tunnel::quic::{EDGE_ALPN, EDGE_SNI, ensure_crypto_provider, ring_crypto_provider};
use swarmoo_tunnel::rpc::MAX_RPC_FRAME_BYTES;
use swarmoo_tunnel::{
    QuickTunnelCredentials, SupervisorTimings, TunnelBackend, TunnelError, verify_announcement,
};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

struct MockCert {
    cert_pem: Vec<u8>,
    server_config: quinn::ServerConfig,
}

fn generate_mock_edge_cert() -> MockCert {
    ensure_crypto_provider();
    let certified =
        rcgen::generate_simple_self_signed(vec![EDGE_SNI.to_string()]).expect("rcgen cert");
    let cert_pem = certified.cert.pem().into_bytes();
    let cert_der = rustls::pki_types::CertificateDer::from(certified.cert.der().to_vec());
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()),
    );
    let mut tls = rustls::ServerConfig::builder_with_provider(ring_crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .expect("server rustls config");
    tls.alpn_protocols = vec![EDGE_ALPN.to_vec()];
    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(tls).expect("quinn crypto");
    MockCert {
        cert_pem,
        server_config: quinn::ServerConfig::with_crypto(Arc::new(quic)),
    }
}

struct MockBackend {
    provision_calls: Arc<AtomicUsize>,
    edge_addr: SocketAddr,
    cert_pem: Vec<u8>,
    hostname: String,
}

impl TunnelBackend for MockBackend {
    fn provision(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<QuickTunnelCredentials, TunnelError>> + Send>> {
        self.provision_calls.fetch_add(1, Ordering::SeqCst);
        let hostname = self.hostname.clone();
        Box::pin(async move {
            Ok(QuickTunnelCredentials {
                tunnel_id: [0x55; 16],
                account_tag: "mock-acct".to_string(),
                tunnel_secret: b"mock-secret-24-bytes-xyz".to_vec(),
                hostname,
            })
        })
    }

    fn discover_edge_addrs(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, TunnelError>> + Send>> {
        let addr = self.edge_addr;
        Box::pin(async move { Ok(vec![addr]) })
    }

    fn extra_root_certs_pem(&self) -> Option<Vec<u8>> {
        Some(self.cert_pem.clone())
    }

    fn timings(&self) -> SupervisorTimings {
        SupervisorTimings {
            provision_backoff_base: Duration::from_millis(10),
            reconnect_backoff_base: Duration::from_millis(10),
            graceful_unregister_timeout: Duration::from_millis(500),
            quic_handshake_timeout: Duration::from_secs(5),
            rpc_timeout: Duration::from_secs(5),
            ..SupervisorTimings::default()
        }
    }
}

async fn run_mock_edge_once(edge: quinn::Endpoint) {
    let conn = edge.accept().await.unwrap().await.unwrap();
    let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await.unwrap();

    let f0 = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    assert_eq!(
        decode_rpc_message(&f0).unwrap(),
        RpcMessage::Bootstrap { question_id: 0 }
    );
    write_framed_message(&mut ctrl_send, &encode_bootstrap_return(0, 0))
        .await
        .unwrap();
    let _ = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();

    let f2 = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    match decode_rpc_message(&f2).unwrap() {
        RpcMessage::Call(call) => {
            assert_eq!(call.interface_id, REGISTRATION_SERVER_INTERFACE_ID);
            assert_eq!(call.method_id, METHOD_REGISTER_CONNECTION);
        }
        other => panic!("expected registerConnection, got {other:?}"),
    }
    write_framed_message(
        &mut ctrl_send,
        &encode_register_connection_return(
            1,
            &ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![0xAB; 16],
                location_name: "SJC".into(),
                tunnel_is_remotely_managed: false,
            }),
        ),
    )
    .await
    .unwrap();
    let _ = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();

    if let Ok(frame) = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES).await
        && let Ok(RpcMessage::Call(call)) = decode_rpc_message(&frame)
        && call.method_id == METHOD_UNREGISTER_CONNECTION
    {
        let _ = write_framed_message(&mut ctrl_send, &encode_empty_return(call.question_id)).await;
    }
}

async fn http_get(
    addr: SocketAddr,
    path: &str,
    cookie: Option<&str>,
    accept_gzip: bool,
) -> (StatusCode, http::HeaderMap, Vec<u8>) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = Request::builder()
        .method("GET")
        .uri(path)
        .header(header::HOST, addr.to_string());
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    if accept_gzip {
        builder = builder.header(header::ACCEPT_ENCODING, "gzip");
    }
    let resp = sender
        .send_request(builder.body(Empty::<Bytes>::new()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

async fn http_post_json(
    addr: SocketAddr,
    path: &str,
    body_json: &str,
    cookie: Option<&str>,
) -> (StatusCode, http::HeaderMap, Vec<u8>) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, addr.to_string())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let resp = sender
        .send_request(builder.body(Full::new(Bytes::from(body_json.to_owned()))).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(status.success());
    (tmp, repo)
}

async fn setup_core(
    home: PathBuf,
    remote: Arc<RemoteActor>,
) -> (Arc<DaemonCore>, ScriptedPtyBackend) {
    let pty = ScriptedPtyBackend::new();
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(
        SwarmooPaths::from_home(home),
        DaemonDeps {
            pty_backend: Arc::new(pty.clone()),
            probe_env: Arc::new(OsProbeEnv),
            remote,
            options: DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                ..Default::default()
            },
        },
        shutdown_tx,
    )
    .await
    .unwrap();
    (core, pty)
}

#[tokio::test]
async fn test_remote_off_by_default_toggle_signed_bookmark_auth_ws_pty_and_inbox_approval() {
    let cert = generate_mock_edge_cert();
    let edge =
        quinn::Endpoint::server(cert.server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let edge_addr = edge.local_addr().unwrap();
    let edge_task = tokio::spawn(run_mock_edge_once(edge));

    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(MockBackend {
        provision_calls: Arc::clone(&provision_calls),
        edge_addr,
        cert_pem: cert.cert_pem,
        hostname: "swarmoo-remote-test.trycloudflare.com".into(),
    });
    let remote = Arc::new(RemoteActor::with_bind_and_backend(
        "127.0.0.1:0".into(),
        backend,
    ));

    let (tmp, repo) = init_temp_repo();
    let (core, pty) = setup_core(tmp.path().join("home"), Arc::clone(&remote)).await;

    // 1. OFF by default: zero tunnel provision calls, disabled status.
    assert_eq!(provision_calls.load(Ordering::SeqCst), 0);
    let snap = match core.handle_request(IpcRequest::GetSnapshot).await {
        IpcResponse::Ok(v) => v,
        other => panic!("unexpected snapshot: {other:?}"),
    };
    assert_eq!(snap["remote"]["enabled"], false);
    assert!(snap["remote"]["lan_url"].is_null());

    // Create a project and a worker bot to test live PTY streaming + ShimCheck approval.
    let proj_resp = core
        .handle_request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("p1".into()),
            name: "Demo".into(),
            primary_repo_path: repo.clone(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
        }))
        .await;
    assert!(matches!(proj_resp, IpcResponse::Ok(_)));

    let bot_resp = core
        .handle_request(IpcRequest::BotSpawn(BotSpawnSpec {
            id: Some("bot-1".into()),
            project_id: "p1".into(),
            nickname: Some("Bob".into()),
            avatar_id: None,
            engine: EngineKind::Codex,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: false,
            bare_profile: true,
            worktree_slug: None,
            branch: None,
        }))
        .await;
    assert!(matches!(bot_resp, IpcResponse::Ok(_)));

    // 2. Enable Remote Access via IpcRequest::RemoteToggle.
    let toggle_resp = core
        .handle_request(IpcRequest::RemoteToggle {
            enabled: true,
            password: Some("s3cr3t-pass".into()),
        })
        .await;
    let initial_status: RemoteStatus = match toggle_resp {
        IpcResponse::Ok(v) => serde_json::from_value(v).unwrap(),
        other => panic!("RemoteToggle failed: {other:?}"),
    };
    assert!(initial_status.enabled);
    let lan_url = initial_status.lan_url.expect("lan_url bound");
    let listen_addr: SocketAddr = lan_url.strip_prefix("http://").unwrap().parse().unwrap();

    // Wait for mock Cloudflare Quick Tunnel Connected + Ed25519 signed bookmark announcement.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let connected_status = loop {
        let st = core.remote().status();
        if st.tunnel_url.is_some() && st.bookmark_signature_hex.is_some() {
            break st;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for tunnel URL: {st:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        connected_status.tunnel_url.as_deref(),
        Some("https://swarmoo-remote-test.trycloudflare.com:443")
    );
    assert_eq!(provision_calls.load(Ordering::SeqCst), 1);

    let id = remote.bookmark_identity().expect("bookmark identity");
    let ann = remote.signed_announcement().expect("signed announcement");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        verify_announcement(&ann, &id.topic_id, &id.ed25519_public_key_b64, now).unwrap(),
        "https://swarmoo-remote-test.trycloudflare.com:443"
    );
    assert_eq!(
        connected_status.bookmark_signature_hex.as_deref(),
        Some(ann.signature_hex().unwrap().as_str())
    );

    // 3. Embedded pre-gzipped Web SPA assets (incl. vendored xterm.js) work regardless of CWD.
    let (st, hdrs, body_gz) = http_get(listen_addr, "/", None, true).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::CONTENT_ENCODING).unwrap(), "gzip");
    let mut html = String::new();
    GzDecoder::new(body_gz.as_slice())
        .read_to_string(&mut html)
        .unwrap();
    assert!(html.contains("terminal-screen"));
    assert!(html.contains("inbox-drawer"));
    assert!(html.contains("/vendor/xterm.css"));
    assert!(html.contains(r#"type="module""#));

    for (asset_path, expected_ct, marker) in [
        ("/vendor/xterm.mjs", "application/javascript", "Terminal"),
        ("/vendor/addon-fit.mjs", "application/javascript", "FitAddon"),
        ("/vendor/xterm.css", "text/css", ".xterm"),
        ("/app.js", "application/javascript", "term.onResize"),
    ] {
        let (code, h, gz) = http_get(listen_addr, asset_path, None, true).await;
        assert_eq!(code, StatusCode::OK, "expected 200 on {asset_path}");
        assert_eq!(
            h.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
            Some("gzip"),
            "expected gzip on {asset_path}"
        );
        assert!(
            h.get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.contains(expected_ct)),
            "unexpected Content-Type on {asset_path}"
        );
        let mut decoded = String::new();
        GzDecoder::new(gz.as_slice())
            .read_to_string(&mut decoded)
            .unwrap();
        assert!(
            decoded.contains(marker),
            "expected {marker:?} in {asset_path}"
        );
    }

    let (_, _, app_js_raw) = http_get(listen_addr, "/app.js", None, false).await;
    let app_js = String::from_utf8_lossy(&app_js_raw);
    assert!(app_js.contains("term.reset()"));
    assert!(app_js.contains("term.write("));
    assert!(app_js.contains("term.onData("));
    assert!(!app_js.contains("stripVt"));

    let (st_trav, _, _) = http_get(listen_addr, "/../etc/passwd", None, false).await;
    assert_eq!(st_trav, StatusCode::NOT_FOUND);

    // 4. Auth enforcement: unauthenticated HTTP & WS rejected with 401; wrong password rejected.
    for path in ["/_remote/status", "/_remote/bots", "/_remote/inbox"] {
        let (code, _, _) = http_get(listen_addr, path, None, false).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "expected 401 on {path}");
    }
    let (ws_unauth, _, _) = http_get(listen_addr, "/ws", None, false).await;
    assert_eq!(ws_unauth, StatusCode::UNAUTHORIZED);

    let (bad_login, _, _) = http_post_json(
        listen_addr,
        "/_remote/login",
        r#"{"password":"wrong"}"#,
        None,
    )
    .await;
    assert_eq!(bad_login, StatusCode::UNAUTHORIZED);

    let (ok_login, login_hdrs, _) = http_post_json(
        listen_addr,
        "/_remote/login",
        r#"{"password":"s3cr3t-pass"}"#,
        None,
    )
    .await;
    assert_eq!(ok_login, StatusCode::OK);
    let set_cookie = login_hdrs
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    // 5. Authenticated unified binary WebSocket: live Bot PTY + Inbox approval unblocking ShimCheck!
    let ws_req = Request::builder()
        .uri(format!("ws://{listen_addr}/ws"))
        .header(header::HOST, listen_addr.to_string())
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(
            header::SEC_WEBSOCKET_KEY,
            tokio_tungstenite::tungstenite::handshake::client::generate_key(),
        )
        .header(header::COOKIE, &cookie_pair)
        .body(())
        .unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    // Attach to bot-1 and verify snapshot arrives.
    pty.emit_output("bot-1", PtyOutputMsg::Data(b"booted-ok\r\n".to_vec()));
    ws.send(Message::Text(
        r#"{"type":"pty_attach","bot_id":"bot-1","cols":120,"rows":36}"#.into(),
    ))
    .await
    .unwrap();

    let mut saw_snapshot = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !saw_snapshot {
        let msg = tokio::time::timeout(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
            ws.next(),
        )
        .await
        .expect("timed out waiting for PtySnapshot")
        .unwrap()
        .unwrap();
        if let Message::Binary(bin) = msg
            && bin.first() == Some(&WS_TAG_PTY_SNAPSHOT)
        {
            assert!(String::from_utf8_lossy(&bin[1..]).contains("booted-ok"));
            saw_snapshot = true;
        }
    }

    // Live PTY output delta arrives as binary WS_TAG_PTY_OUTPUT.
    pty.emit_output("bot-1", PtyOutputMsg::Data(b"live-delta\r\n".to_vec()));
    let mut saw_output = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !saw_output {
        let msg = tokio::time::timeout(
            deadline.saturating_duration_since(tokio::time::Instant::now()),
            ws.next(),
        )
        .await
        .expect("timed out waiting for PtyOutput")
        .unwrap()
        .unwrap();
        if let Message::Binary(bin) = msg
            && bin.first() == Some(&WS_TAG_PTY_OUTPUT)
            && String::from_utf8_lossy(&bin[1..]).contains("live-delta")
        {
            saw_output = true;
        }
    }

    // Send raw Ctrl+C (0x03) over binary WS_TAG_PTY_INPUT and verify it reaches the Bot PTY.
    ws.send(Message::Binary(vec![WS_TAG_PTY_INPUT, 0x03].into()))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if pty.sent_bytes("bot-1").contains(&0x03) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "Ctrl+C did not reach bot-1 PTY");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Spawn suspended ShimCheck (`git push`) -> approve over the SAME WebSocket!
    let core_shim = Arc::clone(&core);
    let repo_shim = repo.clone();
    let shim_task = tokio::spawn(async move {
        core_shim
            .handle_request(IpcRequest::ShimCheck {
                bot_id: "bot-1".into(),
                program: "git".into(),
                args: vec!["push".into(), "origin".into(), "main".into()],
                cwd: repo_shim,
            })
            .await
    });

    // Wait for `inbox_updated` containing the pending approval item, then approve it.
    let approval_id = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let msg = tokio::time::timeout(
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                ws.next(),
            )
            .await
            .expect("timed out waiting for inbox_updated")
            .unwrap()
            .unwrap();
            if let Message::Text(txt) = msg
                && let Ok(WsServerMsg::InboxUpdated { items, .. }) = serde_json::from_str(&txt)
                && let Some(item) = items.into_iter().find(|i| {
                    matches!(i.status, swarmoo_core::InboxStatus::Pending)
                        && matches!(i.category, swarmoo_core::InboxCategory::Approval)
                })
            {
                break item.id;
            }
        }
    };

    ws.send(Message::Text(
        serde_json::json!({
            "type": "inbox_resolve",
            "item_id": approval_id,
            "approved": true,
            "note": "approved from remote ws",
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let verdict = tokio::time::timeout(Duration::from_secs(3), shim_task)
        .await
        .expect("ShimCheck should unblock immediately after WS approve")
        .unwrap();
    assert!(matches!(
        verdict,
        IpcResponse::ShimVerdict { allow: true, .. }
    ));

    let _ = ws.close(None).await;

    // 6. Toggle Remote Access OFF -> tears down HTTP listener and tunnel cleanly.
    let off_resp = core
        .handle_request(IpcRequest::RemoteToggle {
            enabled: false,
            password: None,
        })
        .await;
    let off_status: RemoteStatus = match off_resp {
        IpcResponse::Ok(v) => serde_json::from_value(v).unwrap(),
        other => panic!("RemoteToggle off failed: {other:?}"),
    };
    assert!(!off_status.enabled);
    assert!(off_status.tunnel_url.is_none());
    assert!(TcpStream::connect(listen_addr).await.is_err());

    edge_task.await.unwrap();
    core.shutdown().await;
}
