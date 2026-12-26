//! Opt-in Remote Access actor managing loopback/LAN HTTP+WS and pure-Rust Cloudflare Quick Tunnel.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use swarmoo_core::{IpcRequest, IpcResponse, RemoteStatus};
use swarmoo_tunnel::{
    BookmarkIdentity, DefaultTunnelBackend, QuickTunnelHandle, RemoteTunnelState,
    SignedBookmarkAnnouncement, TunnelBackend, TunnelEvent, spawn_quick_tunnel_with_backend,
};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::remote::auth::SessionAuth;
use crate::remote::http::{DaemonTunnelOrigin, RemoteHttpState, run_http_server};
use crate::remote_hook::{BoxFuture, RemoteContext, RemoteController};

struct ActiveRemote {
    http_shutdown_tx: watch::Sender<bool>,
    http_task: JoinHandle<()>,
    tunnel_handle: QuickTunnelHandle,
}

#[derive(Default)]
struct RemoteState {
    status: RemoteStatus,
    identity: Option<BookmarkIdentity>,
    announcement: Option<SignedBookmarkAnnouncement>,
}

/// Manages opt-in Remote Access (OFF by default; zero listeners or egress until enabled).
pub struct RemoteActor {
    bind_addr_override: Option<String>,
    backend: Arc<dyn TunnelBackend>,
    state: Arc<Mutex<RemoteState>>,
    active: tokio::sync::Mutex<Option<ActiveRemote>>,
}

impl Default for RemoteActor {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteActor {
    pub fn new() -> Self {
        Self {
            bind_addr_override: None,
            backend: Arc::new(DefaultTunnelBackend),
            state: Arc::new(Mutex::new(RemoteState::default())),
            active: tokio::sync::Mutex::new(None),
        }
    }

    pub fn with_bind_and_backend(bind_addr: String, backend: Arc<dyn TunnelBackend>) -> Self {
        Self {
            bind_addr_override: Some(bind_addr),
            backend,
            state: Arc::new(Mutex::new(RemoteState::default())),
            active: tokio::sync::Mutex::new(None),
        }
    }

    pub fn bookmark_identity(&self) -> Option<BookmarkIdentity> {
        self.state.lock().identity.clone()
    }

    pub fn signed_announcement(&self) -> Option<SignedBookmarkAnnouncement> {
        self.state.lock().announcement.clone()
    }

    async fn stop_active(&self) {
        let prev = self.active.lock().await.take();
        if let Some(active) = prev {
            let _ = active.http_shutdown_tx.send(true);
            let _ = active.http_task.await;
            active.tunnel_handle.shutdown().await;
        }
        let mut g = self.state.lock();
        g.status = RemoteStatus::default();
        g.announcement = None;
    }
}

impl RemoteController for RemoteActor {
    fn status(&self) -> RemoteStatus {
        self.state.lock().status.clone()
    }

    fn toggle<'a>(
        &'a self,
        enabled: bool,
        password: Option<String>,
        ctx: RemoteContext,
    ) -> BoxFuture<'a, Result<RemoteStatus, String>> {
        Box::pin(async move {
            if !enabled {
                self.stop_active().await;
                return Ok(RemoteStatus::default());
            }

            let pw = password
                .filter(|p| !p.is_empty())
                .ok_or_else(|| "password is required to enable remote access".to_string())?;
            let auth = Arc::new(SessionAuth::new(&pw)?);

            self.stop_active().await;

            let bind_addr = if let Some(ref addr) = self.bind_addr_override {
                addr.clone()
            } else {
                match ctx.core.handle_request(IpcRequest::ConfigGet).await {
                    IpcResponse::Ok(v) => v
                        .get("remote")
                        .and_then(|r| r.get("bind_addr"))
                        .and_then(|b| b.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| "127.0.0.1:0".to_string()),
                    _ => "127.0.0.1:0".to_string(),
                }
            };

            let listener = TcpListener::bind(&bind_addr)
                .await
                .map_err(|e| format!("failed to bind remote listener on {bind_addr}: {e}"))?;
            let local_addr = listener
                .local_addr()
                .map_err(|e| format!("failed to read listener address: {e}"))?;
            let lan_url = format!("http://{local_addr}");

            let identity = {
                let mut g = self.state.lock();
                if let Some(ref existing) = g.identity {
                    existing.clone()
                } else {
                    let generated = BookmarkIdentity::generate()
                        .map_err(|e| format!("failed to generate Ed25519 identity: {e}"))?;
                    g.identity = Some(generated.clone());
                    generated
                }
            };

            let (http_shutdown_tx, http_shutdown_rx) = watch::channel(false);
            let http_state = Arc::new(RemoteHttpState {
                core: Arc::clone(&ctx.core),
                auth,
                shutdown_rx: http_shutdown_rx.clone(),
            });
            let http_task = tokio::spawn(run_http_server(
                listener,
                Arc::clone(&http_state),
                http_shutdown_rx,
            ));

            let state_ref = Arc::clone(&self.state);
            let identity_cb = identity.clone();
            let on_event = Arc::new(move |ev: TunnelEvent| {
                if let TunnelEvent::StateChanged(tunnel_state) = ev {
                    let mut g = state_ref.lock();
                    match tunnel_state {
                        RemoteTunnelState::Connected { public_url, .. } => {
                            let now = unix_now_secs();
                            match identity_cb.sign_announcement(&public_url, now) {
                                Ok(ann) => {
                                    let sig_hex = ann.signature_hex().ok();
                                    g.status.tunnel_url = Some(ann.url.clone());
                                    g.status.bookmark_signature_hex = sig_hex;
                                    g.status.last_error = None;
                                    g.announcement = Some(ann);
                                }
                                Err(err) => {
                                    g.status.tunnel_url = Some(public_url);
                                    g.status.last_error = Some(err.to_string());
                                }
                            }
                        }
                        RemoteTunnelState::Error { message, .. } => {
                            g.status.last_error = Some(message);
                        }
                        RemoteTunnelState::Disabled => {
                            g.status.tunnel_url = None;
                            g.status.bookmark_signature_hex = None;
                            g.announcement = None;
                        }
                        RemoteTunnelState::Connecting { .. }
                        | RemoteTunnelState::Reconnecting { .. } => {}
                    }
                }
            });

            let origin = Arc::new(DaemonTunnelOrigin { state: http_state });
            let tunnel_handle =
                spawn_quick_tunnel_with_backend(origin, Arc::clone(&self.backend), on_event);

            let snapshot = {
                let mut g = self.state.lock();
                g.status = RemoteStatus {
                    enabled: true,
                    lan_url: Some(lan_url),
                    tunnel_url: None,
                    bookmark_signature_hex: None,
                    last_error: None,
                };
                g.announcement = None;
                g.status.clone()
            };

            *self.active.lock().await = Some(ActiveRemote {
                http_shutdown_tx,
                http_task,
                tunnel_handle,
            });

            Ok(snapshot)
        })
    }

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.stop_active().await;
        })
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
