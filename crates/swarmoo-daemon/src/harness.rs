use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use swarmoo_core::{IpcRequest, IpcResponse, SwarmooPaths};
use swarmoo_quota::{OsProbeEnv, ProbeEnv};
use swarmoo_tunnel::{DefaultTunnelBackend, TunnelBackend};
use tokio::sync::watch;

use crate::engine::{DaemonCore, DaemonDeps, DaemonOptions};
use crate::pty_backend::ScriptedPtyBackend;

pub struct DaemonHarness {
    core: Arc<DaemonCore>,
    pty: ScriptedPtyBackend,
}

impl DaemonHarness {
    pub async fn start(home: PathBuf) -> Self {
        Self::start_with_probe(home, Arc::new(OsProbeEnv)).await
    }

    pub async fn start_with_probe(home: PathBuf, probe_env: Arc<dyn ProbeEnv>) -> Self {
        Self::start_with_ports(home, probe_env, Arc::new(DefaultTunnelBackend)).await
    }

    pub async fn start_with_tunnel(
        home: PathBuf,
        tunnel_backend: Arc<dyn TunnelBackend>,
    ) -> Self {
        Self::start_with_ports(home, Arc::new(OsProbeEnv), tunnel_backend).await
    }

    pub async fn start_with_ports(
        home: PathBuf,
        probe_env: Arc<dyn ProbeEnv>,
        tunnel_backend: Arc<dyn TunnelBackend>,
    ) -> Self {
        Self::start_with_options(
            home,
            probe_env,
            tunnel_backend,
            DaemonOptions {
                submit_delay: Duration::ZERO,
                enable_os_inhibit: false,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn start_with_options(
        home: PathBuf,
        probe_env: Arc<dyn ProbeEnv>,
        tunnel_backend: Arc<dyn TunnelBackend>,
        options: DaemonOptions,
    ) -> Self {
        let pty = ScriptedPtyBackend::new();
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let core = DaemonCore::init(
            SwarmooPaths::from_home(home),
            DaemonDeps {
                pty_backend: Arc::new(pty.clone()),
                probe_env,
                tunnel_backend,
                remote_bind_addr: Some("127.0.0.1:0".into()),
                options,
            },
            shutdown_tx,
        )
        .await
        .expect("DaemonHarness failed to initialize");
        Self { core, pty }
    }

    pub async fn tick(&self) {
        self.core.tick(self.core.now_utc_ts()).await;
    }

    pub async fn tick_at(&self, now: i64) {
        self.core.tick(now).await;
    }

    pub fn core(&self) -> &Arc<DaemonCore> {
        &self.core
    }

    pub fn pty(&self) -> &ScriptedPtyBackend {
        &self.pty
    }

    pub async fn request(&self, req: IpcRequest) -> IpcResponse {
        self.core.handle_request(req).await
    }

    pub fn request_sync(&self, req: IpcRequest) -> IpcResponse {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.core.handle_request(req))
        })
    }

    pub async fn shutdown(self) {
        self.core.shutdown().await;
    }
}
