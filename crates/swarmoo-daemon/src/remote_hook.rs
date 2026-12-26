use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use swarmoo_core::RemoteStatus;

use crate::engine::DaemonCore;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone)]
pub struct RemoteContext {
    pub core: Arc<DaemonCore>,
}

/// Extension hook plugged in by Ticket 12 (`src/remote/**`) to manage the
/// opt-in loopback/LAN HTTP+WS server and pure-Rust Cloudflare Quick Tunnel.
pub trait RemoteController: Send + Sync {
    fn status(&self) -> RemoteStatus;

    fn toggle<'a>(
        &'a self,
        enabled: bool,
        password: Option<String>,
        ctx: RemoteContext,
    ) -> BoxFuture<'a, Result<RemoteStatus, String>>;

    fn shutdown<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

#[derive(Default)]
pub struct NoopRemoteController;

impl RemoteController for NoopRemoteController {
    fn status(&self) -> RemoteStatus {
        RemoteStatus::default()
    }

    fn toggle<'a>(
        &'a self,
        enabled: bool,
        _password: Option<String>,
        _ctx: RemoteContext,
    ) -> BoxFuture<'a, Result<RemoteStatus, String>> {
        Box::pin(async move {
            if enabled {
                Err("remote access controller not registered".into())
            } else {
                Ok(RemoteStatus::default())
            }
        })
    }
}
