//! Hermetic loopback Mock QUIC Edge integration tests for `swarmoo-tunnel` (strictly offline, zero SSH).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use swarmoo_tunnel::api::classify_provision_http_status;
use swarmoo_tunnel::capnp_wire::{
    ConnectRequest, ConnectResponse, ConnectionDetails, ConnectionError, ConnectionResponse,
    ConnectionType, DATA_STREAM_PROTOCOL_SIGNATURE, HTTP_HEADER_PREFIX, HTTP_HOST_KEY,
    HTTP_METHOD_KEY, HTTP_STATUS_KEY, METHOD_REGISTER_CONNECTION, METHOD_UNREGISTER_CONNECTION,
    PROTOCOL_V1, REGISTRATION_SERVER_INTERFACE_ID, RpcMessage, decode_connect_response,
    decode_register_connection_params_from_call, decode_rpc_message, encode_bootstrap_return,
    encode_connect_request, encode_empty_return, encode_register_connection_return,
    read_framed_message, write_framed_message,
};
use swarmoo_tunnel::quic::{EDGE_ALPN, EDGE_SNI, ensure_crypto_provider, ring_crypto_provider};
use swarmoo_tunnel::rpc::{DEFAULT_CLOUDFLARED_FEATURES, MAX_RPC_FRAME_BYTES};
use swarmoo_tunnel::{
    QuickTunnelCredentials, RemoteTunnelState, SupervisorTimings, TunnelBackend, TunnelError,
    TunnelEvent, TunnelHttpRequest, TunnelHttpResponse, TunnelOrigin, TunnelStage,
    TunnelWsDecision, TunnelWsRequest, spawn_quick_tunnel_with_backend,
};
use tokio::sync::Notify;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

fn fast_timings() -> SupervisorTimings {
    SupervisorTimings {
        provision_backoff_base: Duration::from_millis(15),
        provision_429_min_backoff: Duration::from_millis(30),
        outage_probe_interval: Duration::from_secs(10),
        outage_retry_in_secs: 60,
        reconnect_backoff_base: Duration::from_millis(15),
        reconnect_max_backoff: Duration::from_millis(100),
        reprovision_cooldown: Duration::from_millis(20),
        graceful_unregister_timeout: Duration::from_secs(2),
        quic_handshake_timeout: Duration::from_secs(5),
        edge_race_concurrency: swarmoo_tunnel::supervisor::EDGE_RACE_CONCURRENCY,
        edge_race_stagger: swarmoo_tunnel::supervisor::EDGE_RACE_STAGGER,
        rpc_timeout: Duration::from_secs(5),
        max_reconnect_attempts: 3,
        max_provision_failures_before_error: 3,
        public_dns_initial_delay: Duration::from_millis(5),
        public_dns_poll_interval: Duration::from_millis(5),
        public_dns_timeout: Duration::from_millis(40),
    }
}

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

    let quic_server_crypto =
        quinn::crypto::rustls::QuicServerConfig::try_from(tls).expect("quinn server crypto");
    MockCert {
        cert_pem,
        server_config: quinn::ServerConfig::with_crypto(Arc::new(quic_server_crypto)),
    }
}

fn bind_mock_edge_endpoint(server_config: quinn::ServerConfig) -> (quinn::Endpoint, SocketAddr) {
    let endpoint =
        quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).expect("server bind");
    let addr = endpoint.local_addr().expect("local addr");
    (endpoint, addr)
}

fn sample_creds(hostname: &str, id_byte: u8) -> QuickTunnelCredentials {
    QuickTunnelCredentials {
        tunnel_id: [id_byte; 16],
        account_tag: "mock-acct".to_string(),
        tunnel_secret: b"mock-secret-24-bytes-xyz".to_vec(),
        hostname: hostname.to_string(),
    }
}

struct TestOrigin;

impl TunnelOrigin for TestOrigin {
    fn handle_http(
        &self,
        req: TunnelHttpRequest,
    ) -> Pin<Box<dyn Future<Output = TunnelHttpResponse> + Send>> {
        Box::pin(async move {
            let mut headers = HeaderMap::new();
            match req.uri.path() {
                "/index.html" => {
                    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
                    headers.insert(
                        "x-public-host",
                        HeaderValue::from_str(&req.public_hostname).unwrap(),
                    );
                    TunnelHttpResponse::new(
                        StatusCode::OK,
                        headers,
                        Bytes::from_static(b"<h1>hello swarmoo</h1>"),
                    )
                }
                "/_remote/login" => {
                    headers.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    );
                    TunnelHttpResponse::new(StatusCode::OK, headers, req.body)
                }
                _ => TunnelHttpResponse::new(
                    StatusCode::NOT_FOUND,
                    headers,
                    Bytes::from_static(b"not found"),
                ),
            }
        })
    }

    fn handle_websocket(
        &self,
        req: TunnelWsRequest,
    ) -> Pin<Box<dyn Future<Output = TunnelWsDecision> + Send>> {
        Box::pin(async move {
            let version_ok = req
                .headers
                .get("sec-websocket-version")
                .and_then(|v| v.to_str().ok())
                == Some("13");
            let key = req
                .headers
                .get("sec-websocket-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let expected_origin = format!("https://{}", req.public_hostname);
            let origin_ok = req
                .headers
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|o| o.eq_ignore_ascii_case(&expected_origin));

            if !origin_ok {
                return TunnelWsDecision::Reject(TunnelHttpResponse::new(
                    StatusCode::FORBIDDEN,
                    HeaderMap::new(),
                    Bytes::from_static(b"forbidden origin"),
                ));
            }
            let Some(ws_key) = key.filter(|k| !k.is_empty() && version_ok) else {
                return TunnelWsDecision::Reject(TunnelHttpResponse::new(
                    StatusCode::BAD_REQUEST,
                    HeaderMap::new(),
                    Bytes::from_static(b"bad ws headers"),
                ));
            };

            let accept = derive_accept_key(ws_key.as_bytes());
            let mut headers = HeaderMap::new();
            headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
            headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
            headers.insert(
                "sec-websocket-accept",
                HeaderValue::from_str(&accept).unwrap(),
            );
            TunnelWsDecision::Accept {
                response: TunnelHttpResponse::new(
                    StatusCode::SWITCHING_PROTOCOLS,
                    headers,
                    Bytes::new(),
                ),
                on_upgraded: Box::new(move |stream| {
                    Box::pin(async move {
                        let mut ws =
                            WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
                        while let Some(Ok(msg)) = ws.next().await {
                            match msg {
                                Message::Text(txt) => {
                                    let _ =
                                        ws.send(Message::Text(format!("echo:{txt}").into())).await;
                                }
                                Message::Close(_) => break,
                                _ => {}
                            }
                        }
                    })
                }),
            }
        })
    }
}

struct EventCollector {
    states: Mutex<Vec<RemoteTunnelState>>,
    notify: Notify,
}

impl EventCollector {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            states: Mutex::new(Vec::new()),
            notify: Notify::new(),
        })
    }

    fn callback(self: &Arc<Self>) -> Arc<dyn Fn(TunnelEvent) + Send + Sync> {
        let this = Arc::clone(self);
        Arc::new(move |ev| {
            if let TunnelEvent::StateChanged(st) = ev {
                this.states.lock().unwrap().push(st);
            }
            this.notify.notify_waiters();
        })
    }

    async fn wait_for_state(
        &self,
        timeout: Duration,
        mut pred: impl FnMut(&RemoteTunnelState) -> bool,
    ) -> RemoteTunnelState {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(found) = self.states.lock().unwrap().iter().find(|s| pred(s)).cloned() {
                return found;
            }
            let now = tokio::time::Instant::now();
            assert!(
                now < deadline,
                "timed out waiting for state; observed states: {:?}",
                *self.states.lock().unwrap()
            );
            let _ = tokio::time::timeout(deadline - now, self.notify.notified()).await;
        }
    }

    fn states(&self) -> Vec<RemoteTunnelState> {
        self.states.lock().unwrap().clone()
    }
}

struct ScriptedBackend {
    provision_fn:
        Box<dyn Fn(usize) -> Result<QuickTunnelCredentials, TunnelError> + Send + Sync>,
    provision_calls: Arc<AtomicUsize>,
    edge_addrs: Vec<SocketAddr>,
    cert_pem: Vec<u8>,
    timings: SupervisorTimings,
    verify_dns: bool,
    dns_fn: Box<dyn Fn(&str, usize) -> Result<bool, TunnelError> + Send + Sync>,
}

impl ScriptedBackend {
    fn simple(
        provision_fn: impl Fn(usize) -> Result<QuickTunnelCredentials, TunnelError>
        + Send
        + Sync
        + 'static,
        provision_calls: Arc<AtomicUsize>,
        edge_addrs: Vec<SocketAddr>,
        cert_pem: Vec<u8>,
    ) -> Self {
        Self {
            provision_fn: Box::new(provision_fn),
            provision_calls,
            edge_addrs,
            cert_pem,
            timings: fast_timings(),
            verify_dns: false,
            dns_fn: Box::new(|_, _| Ok(true)),
        }
    }
}

impl TunnelBackend for ScriptedBackend {
    fn provision(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<QuickTunnelCredentials, TunnelError>> + Send>> {
        let idx = self.provision_calls.fetch_add(1, Ordering::SeqCst);
        let res = (self.provision_fn)(idx);
        Box::pin(async move { res })
    }

    fn discover_edge_addrs(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, TunnelError>> + Send>> {
        let addrs = self.edge_addrs.clone();
        Box::pin(async move { Ok(addrs) })
    }

    fn extra_root_certs_pem(&self) -> Option<Vec<u8>> {
        Some(self.cert_pem.clone())
    }

    fn timings(&self) -> SupervisorTimings {
        self.timings.clone()
    }

    fn verify_public_dns_enabled(&self) -> bool {
        self.verify_dns
    }

    fn probe_public_hostname_dns(
        &self,
        hostname: &str,
        attempt: usize,
    ) -> Pin<Box<dyn Future<Output = Result<bool, TunnelError>> + Send>> {
        let res = (self.dns_fn)(hostname, attempt);
        Box::pin(async move { res })
    }
}

async fn write_data_stream_request(
    send: &mut quinn::SendStream,
    req: &ConnectRequest,
    body: &[u8],
    finish: bool,
) {
    send.write_all(&DATA_STREAM_PROTOCOL_SIGNATURE).await.unwrap();
    send.write_all(PROTOCOL_V1).await.unwrap();
    let frame = encode_connect_request(req);
    write_framed_message(send, &frame).await.unwrap();
    if !body.is_empty() {
        send.write_all(body).await.unwrap();
    }
    if finish {
        send.finish().unwrap();
    }
}

async fn read_data_stream_response(recv: &mut quinn::RecvStream) -> (ConnectResponse, Vec<u8>) {
    let mut sig = [0u8; 6];
    recv.read_exact(&mut sig).await.unwrap();
    assert_eq!(sig, DATA_STREAM_PROTOCOL_SIGNATURE);
    let mut ver = [0u8; 2];
    recv.read_exact(&mut ver).await.unwrap();
    assert_eq!(&ver, PROTOCOL_V1);
    let frame = read_framed_message(recv, 256 * 1024).await.unwrap();
    let resp = decode_connect_response(&frame).unwrap();
    let body = recv.read_to_end(1024 * 1024).await.unwrap();
    (resp, body)
}

async fn perform_mock_control_handshake(
    ctrl_send: &mut quinn::SendStream,
    ctrl_recv: &mut quinn::RecvStream,
    reg_response: ConnectionResponse,
) -> swarmoo_tunnel::capnp_wire::RegisterConnectionParams {
    let f0 = read_framed_message(ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    assert_eq!(
        decode_rpc_message(&f0).unwrap(),
        RpcMessage::Bootstrap { question_id: 0 }
    );
    write_framed_message(ctrl_send, &encode_bootstrap_return(0, 0))
        .await
        .unwrap();
    let f1 = read_framed_message(ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    assert_eq!(
        decode_rpc_message(&f1).unwrap(),
        RpcMessage::Finish {
            question_id: 0,
            release_result_caps: false,
        }
    );

    let f2 = read_framed_message(ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    match decode_rpc_message(&f2).unwrap() {
        RpcMessage::Call(call) => {
            assert_eq!(call.question_id, 1);
            assert_eq!(call.target_imported_cap, Some(0));
            assert_eq!(call.interface_id, REGISTRATION_SERVER_INTERFACE_ID);
            assert_eq!(call.method_id, METHOD_REGISTER_CONNECTION);
        }
        other => panic!("expected registerConnection call, got {other:?}"),
    }
    let params = decode_register_connection_params_from_call(&f2).unwrap();
    write_framed_message(
        ctrl_send,
        &encode_register_connection_return(1, &reg_response),
    )
    .await
    .unwrap();
    let f3 = read_framed_message(ctrl_recv, MAX_RPC_FRAME_BYTES)
        .await
        .unwrap();
    assert_eq!(
        decode_rpc_message(&f3).unwrap(),
        RpcMessage::Finish {
            question_id: 1,
            release_result_caps: false,
        }
    );
    params
}

#[tokio::test]
async fn test_mock_quic_edge_http_and_websocket_roundtrip() {
    let cert = generate_mock_edge_cert();
    let (edge, addr) = bind_mock_edge_endpoint(cert.server_config);
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ScriptedBackend::simple(
        |_| Ok(sample_creds("mock-app.trycloudflare.com", 0x11)),
        Arc::clone(&provision_calls),
        vec![addr],
        cert.cert_pem,
    ));

    let data_done = Arc::new(Notify::new());
    let data_done_edge = Arc::clone(&data_done);
    let edge_task = tokio::spawn(async move {
        let conn = edge.accept().await.unwrap().await.unwrap();
        let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await.unwrap();
        let params = perform_mock_control_handshake(
            &mut ctrl_send,
            &mut ctrl_recv,
            ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![0xAA; 16],
                location_name: "SJC".to_string(),
                tunnel_is_remotely_managed: false,
            }),
        )
        .await;
        assert_eq!(
            params.options.client.features,
            DEFAULT_CLOUDFLARED_FEATURES
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );

        // HTTP GET /index.html
        let (mut s_send, mut s_recv) = conn.open_bi().await.unwrap();
        write_data_stream_request(
            &mut s_send,
            &ConnectRequest {
                dest: "http://mock-app.trycloudflare.com/index.html".into(),
                connection_type: ConnectionType::Http,
                metadata: vec![
                    (HTTP_METHOD_KEY.into(), "GET".into()),
                    (HTTP_HOST_KEY.into(), "mock-app.trycloudflare.com".into()),
                ],
            },
            &[],
            true,
        )
        .await;
        let (resp, body) = read_data_stream_response(&mut s_recv).await;
        assert!(resp.error.is_empty());
        assert!(
            resp.metadata
                .contains(&(HTTP_STATUS_KEY.into(), "200".into()))
        );
        assert!(
            resp.metadata
                .contains(&(format!("{HTTP_HEADER_PREFIX}x-public-host"), "mock-app.trycloudflare.com".into()))
        );
        assert_eq!(body, b"<h1>hello swarmoo</h1>");

        // WebSocket echo (without Connection/Upgrade headers, matching Cloudflare Edge behavior)
        let (mut ws_send, mut ws_recv) = conn.open_bi().await.unwrap();
        write_data_stream_request(
            &mut ws_send,
            &ConnectRequest {
                dest: "http://mock-app.trycloudflare.com/ws".into(),
                connection_type: ConnectionType::Websocket,
                metadata: vec![
                    (HTTP_METHOD_KEY.into(), "GET".into()),
                    (HTTP_HOST_KEY.into(), "mock-app.trycloudflare.com".into()),
                    (format!("{HTTP_HEADER_PREFIX}origin"), "https://mock-app.trycloudflare.com".into()),
                    (format!("{HTTP_HEADER_PREFIX}sec-websocket-version"), "13".into()),
                    (format!("{HTTP_HEADER_PREFIX}sec-websocket-key"), "dGhlIHNhbXBsZSBub25jZQ==".into()),
                ],
            },
            &[],
            false,
        )
        .await;
        let mut sig = [0u8; 6];
        ws_recv.read_exact(&mut sig).await.unwrap();
        let mut ver = [0u8; 2];
        ws_recv.read_exact(&mut ver).await.unwrap();
        let frame = read_framed_message(&mut ws_recv, 256 * 1024).await.unwrap();
        let ws_resp = decode_connect_response(&frame).unwrap();
        assert!(
            ws_resp
                .metadata
                .contains(&(HTTP_STATUS_KEY.into(), "101".into()))
        );
        let mut ws = WebSocketStream::from_raw_socket(
            swarmoo_tunnel::QuicBidiStream::new(ws_send, ws_recv),
            Role::Client,
            None,
        )
        .await;
        ws.send(Message::Text("ping-swarmoo".into())).await.unwrap();
        let echoed = ws.next().await.unwrap().unwrap();
        assert_eq!(echoed, Message::Text("echo:ping-swarmoo".into()));
        let _ = ws.close(None).await;
        data_done_edge.notify_one();

        // Expect unregisterConnection on graceful shutdown
        let f_unreg = read_framed_message(&mut ctrl_recv, MAX_RPC_FRAME_BYTES)
            .await
            .unwrap();
        match decode_rpc_message(&f_unreg).unwrap() {
            RpcMessage::Call(call) => {
                assert_eq!(call.method_id, METHOD_UNREGISTER_CONNECTION);
                write_framed_message(&mut ctrl_send, &encode_empty_return(call.question_id))
                    .await
                    .unwrap();
            }
            other => panic!("expected unregisterConnection, got {other:?}"),
        }
    });

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    let connected = collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Connected { .. })
        })
        .await;
    assert_eq!(
        connected,
        RemoteTunnelState::Connected {
            public_url: "https://mock-app.trycloudflare.com:443".into(),
            edge_colo: Some("SJC".into()),
            rtt_ms: connected_rtt(&connected),
        }
    );
    assert!(handle.current_rtt_ms().is_some());

    tokio::time::timeout(Duration::from_secs(5), data_done.notified())
        .await
        .expect("HTTP and WebSocket roundtrip completes before shutdown");
    handle.shutdown().await;
    edge_task.await.unwrap();
    assert_eq!(collector.states().last(), Some(&RemoteTunnelState::Disabled));
    assert_eq!(provision_calls.load(Ordering::SeqCst), 1);
}

fn connected_rtt(state: &RemoteTunnelState) -> Option<u32> {
    match state {
        RemoteTunnelState::Connected { rtt_ms, .. } => *rtt_ms,
        _ => None,
    }
}

#[tokio::test]
async fn test_supervisor_edupconn_rotates_without_reprovision() {
    let cert = generate_mock_edge_cert();
    let (edge1, addr1) = bind_mock_edge_endpoint(cert.server_config.clone());
    let (edge2, addr2) = bind_mock_edge_endpoint(cert.server_config);
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let mut timings = fast_timings();
    timings.edge_race_concurrency = 1;
    let backend = Arc::new(ScriptedBackend {
        provision_fn: Box::new(|_| Ok(sample_creds("edup.trycloudflare.com", 0x22))),
        provision_calls: Arc::clone(&provision_calls),
        edge_addrs: vec![addr1, addr2],
        cert_pem: cert.cert_pem,
        timings,
        verify_dns: false,
        dns_fn: Box::new(|_, _| Ok(true)),
    });

    let edge1_task = tokio::spawn(async move {
        let conn = edge1.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn.accept_bi().await.unwrap();
        perform_mock_control_handshake(
            &mut s,
            &mut r,
            ConnectionResponse::Error(ConnectionError {
                cause: "EDUPCONN".into(),
                retry_after_ns: 0,
                should_retry: true,
            }),
        )
        .await;
    });

    let edge2_task = tokio::spawn(async move {
        let conn = edge2.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn.accept_bi().await.unwrap();
        perform_mock_control_handshake(
            &mut s,
            &mut r,
            ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![0xBB; 16],
                location_name: "LAX".into(),
                tunnel_is_remotely_managed: false,
            }),
        )
        .await;
    });

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    let connected = collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Connected { .. })
        })
        .await;
    assert!(matches!(
        connected,
        RemoteTunnelState::Connected {
            edge_colo: Some(ref colo),
            ..
        } if colo == "LAX"
    ));
    assert_eq!(provision_calls.load(Ordering::SeqCst), 1);

    handle.shutdown().await;
    edge1_task.await.unwrap();
    edge2_task.await.unwrap();
}

#[tokio::test]
async fn test_supervisor_transient_drop_preserves_url_then_reprovisions_after_3_failures() {
    let cert = generate_mock_edge_cert();
    let (edge, addr) = bind_mock_edge_endpoint(cert.server_config);
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ScriptedBackend::simple(
        |idx| {
            Ok(sample_creds(
                if idx == 0 {
                    "first.trycloudflare.com"
                } else {
                    "second.trycloudflare.com"
                },
                idx as u8 + 1,
            ))
        },
        Arc::clone(&provision_calls),
        vec![addr],
        cert.cert_pem,
    ));

    let edge_task = tokio::spawn(async move {
        // Initial connection succeeds, then drops abruptly.
        let conn0 = edge.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn0.accept_bi().await.unwrap();
        perform_mock_control_handshake(
            &mut s,
            &mut r,
            ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![1; 16],
                location_name: "SFO".into(),
                tunnel_is_remotely_managed: false,
            }),
        )
        .await;
        conn0.close(1u32.into(), b"drop");

        // Next 3 same-credential reconnects reject transiently.
        for _ in 0..3 {
            let conn = edge.accept().await.unwrap().await.unwrap();
            let (mut s, mut r) = conn.accept_bi().await.unwrap();
            perform_mock_control_handshake(
                &mut s,
                &mut r,
                ConnectionResponse::Error(ConnectionError {
                    cause: "TEMP".into(),
                    retry_after_ns: 0,
                    should_retry: true,
                }),
            )
            .await;
        }

        // Re-provisioned cycle connects cleanly.
        let conn_ok = edge.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn_ok.accept_bi().await.unwrap();
        perform_mock_control_handshake(
            &mut s,
            &mut r,
            ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![2; 16],
                location_name: "ORD".into(),
                tunnel_is_remotely_managed: false,
            }),
        )
        .await;
    });

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Connected { public_url, .. } if public_url.contains("second.trycloudflare.com"))
        })
        .await;

    let states = collector.states();
    assert!(states.iter().any(|s| matches!(
        s,
        RemoteTunnelState::Reconnecting {
            public_url: Some(url),
            attempt: 1,
            stage: TunnelStage::Backoff,
            ..
        } if url == "https://first.trycloudflare.com:443"
    )));
    assert_eq!(provision_calls.load(Ordering::SeqCst), 2);

    handle.shutdown().await;
    edge_task.await.unwrap();
}

#[tokio::test]
async fn test_supervisor_fatal_403_parks_in_error_until_trigger_retry() {
    let cert = generate_mock_edge_cert();
    let (edge, addr) = bind_mock_edge_endpoint(cert.server_config);
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ScriptedBackend::simple(
        |idx| {
            if idx == 0 {
                Err(classify_provision_http_status(
                    StatusCode::FORBIDDEN,
                    None,
                    br#"{"success":false,"errors":[{"message":"forbidden"}]}"#,
                    std::time::SystemTime::now(),
                ))
            } else {
                Ok(sample_creds("recovered.trycloudflare.com", 0x33))
            }
        },
        Arc::clone(&provision_calls),
        vec![addr],
        cert.cert_pem,
    ));

    let edge_task = tokio::spawn(async move {
        let conn = edge.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn.accept_bi().await.unwrap();
        perform_mock_control_handshake(
            &mut s,
            &mut r,
            ConnectionResponse::ConnectionDetails(ConnectionDetails {
                uuid: vec![3; 16],
                location_name: "EWR".into(),
                tunnel_is_remotely_managed: false,
            }),
        )
        .await;
    });

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    let parked = collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Error { retry_in_secs: None, .. })
        })
        .await;
    assert!(matches!(
        parked,
        RemoteTunnelState::Error {
            retry_in_secs: None,
            ..
        }
    ));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(provision_calls.load(Ordering::SeqCst), 1);

    handle.trigger_retry();
    collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Connected { public_url, .. } if public_url.contains("recovered"))
        })
        .await;
    handle.shutdown().await;
    edge_task.await.unwrap();
}

#[tokio::test]
async fn test_supervisor_sustained_outage_enters_error_with_60s_probe() {
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ScriptedBackend::simple(
        |_| Err(TunnelError::ProvisionNetwork("dns offline".into())),
        Arc::clone(&provision_calls),
        vec![],
        Vec::new(),
    ));

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    let err_state = collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(
                s,
                RemoteTunnelState::Error {
                    retry_in_secs: Some(60),
                    ..
                }
            )
        })
        .await;
    assert!(matches!(
        err_state,
        RemoteTunnelState::Error {
            retry_in_secs: Some(60),
            ..
        }
    ));
    assert_eq!(provision_calls.load(Ordering::SeqCst), 3);
    handle.shutdown().await;
}

#[tokio::test]
async fn test_dns_nxdomain_reprovisions_cleanly() {
    let cert = generate_mock_edge_cert();
    let (edge, addr) = bind_mock_edge_endpoint(cert.server_config);
    let provision_calls = Arc::new(AtomicUsize::new(0));
    let backend = Arc::new(ScriptedBackend {
        provision_fn: Box::new(|idx| {
            Ok(sample_creds(
                if idx == 0 {
                    "nx.trycloudflare.com"
                } else {
                    "live.trycloudflare.com"
                },
                idx as u8 + 10,
            ))
        }),
        provision_calls: Arc::clone(&provision_calls),
        edge_addrs: vec![addr],
        cert_pem: cert.cert_pem,
        timings: fast_timings(),
        verify_dns: true,
        dns_fn: Box::new(|hostname, _| Ok(hostname == "live.trycloudflare.com")),
    });

    let edge_task = tokio::spawn(async move {
        for _ in 0..2 {
            let conn = edge.accept().await.unwrap().await.unwrap();
            let (mut s, mut r) = conn.accept_bi().await.unwrap();
            perform_mock_control_handshake(
                &mut s,
                &mut r,
                ConnectionResponse::ConnectionDetails(ConnectionDetails {
                    uuid: vec![9; 16],
                    location_name: "SEA".into(),
                    tunnel_is_remotely_managed: false,
                }),
            )
            .await;
        }
    });

    let collector = EventCollector::new();
    let handle = spawn_quick_tunnel_with_backend(Arc::new(TestOrigin), backend, collector.callback());
    collector
        .wait_for_state(Duration::from_secs(5), |s| {
            matches!(s, RemoteTunnelState::Connected { public_url, .. } if public_url.contains("live.trycloudflare.com"))
        })
        .await;
    assert_eq!(provision_calls.load(Ordering::SeqCst), 2);
    handle.shutdown().await;
    edge_task.await.unwrap();
}
