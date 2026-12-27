use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use swarmoo_core::{EngineKind, IpcRequest, IpcResponse, SwarmooPaths};
use swarmoo_quota::{OsProbeEnv, ProbeEnv};
use swarmoo_tunnel::{DefaultTunnelBackend, TunnelBackend};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::core::{DaemonCore, DaemonDeps, DaemonOptions};
use crate::debug_api::{DebugApiConfig, bind_debug_api_listener, run_debug_api_server};
use crate::pty_backend::ScriptedPtyBackend;
use crate::ratchet::ScriptedRatchetRunner;
use crate::scheduler::StaticCliProbe;
use crate::worker_runner::ScriptedWorkerBackend;

pub struct DaemonHarness {
    core: Arc<DaemonCore>,
    pty: ScriptedPtyBackend,
    workers: ScriptedWorkerBackend,
    ratchets: ScriptedRatchetRunner,
    cli_probe: StaticCliProbe,
    shutdown_tx: watch::Sender<bool>,
    debug_task: Option<JoinHandle<()>>,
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
                debug_api: DebugApiConfig::disabled(),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn start_with_engines(
        home: PathBuf,
        engines: impl IntoIterator<Item = EngineKind>,
    ) -> Self {
        let pty = ScriptedPtyBackend::new();
        let workers = ScriptedWorkerBackend::new();
        let ratchets = ScriptedRatchetRunner::new();
        let cli_probe = StaticCliProbe::new(engines);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let core = DaemonCore::init(
            SwarmooPaths::from_home(home),
            DaemonDeps {
                pty_backend: Arc::new(pty.clone()),
                worker_backend: Arc::new(workers.clone()),
                ratchet_runner: Arc::new(ratchets.clone()),
                cli_probe: Arc::new(cli_probe.clone()),
                probe_env: Arc::new(OsProbeEnv),
                tunnel_backend: Arc::new(DefaultTunnelBackend),
                remote_bind_addr: Some("127.0.0.1:0".into()),
                options: DaemonOptions {
                    submit_delay: Duration::ZERO,
                    enable_os_inhibit: false,
                    debug_api: DebugApiConfig::disabled(),
                    ..Default::default()
                },
            },
            shutdown_tx.clone(),
        )
        .await
        .expect("DaemonHarness failed to initialize");
        Self {
            core,
            pty,
            workers,
            ratchets,
            cli_probe,
            shutdown_tx,
            debug_task: None,
        }
    }

    pub async fn start_with_options(
        home: PathBuf,
        probe_env: Arc<dyn ProbeEnv>,
        tunnel_backend: Arc<dyn TunnelBackend>,
        options: DaemonOptions,
    ) -> Self {
        let pty = ScriptedPtyBackend::new();
        let workers = ScriptedWorkerBackend::new();
        let ratchets = ScriptedRatchetRunner::new();
        let cli_probe = StaticCliProbe::default();
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let core = DaemonCore::init(
            SwarmooPaths::from_home(home),
            DaemonDeps {
                pty_backend: Arc::new(pty.clone()),
                worker_backend: Arc::new(workers.clone()),
                ratchet_runner: Arc::new(ratchets.clone()),
                cli_probe: Arc::new(cli_probe.clone()),
                probe_env,
                tunnel_backend,
                remote_bind_addr: Some("127.0.0.1:0".into()),
                options,
            },
            shutdown_tx.clone(),
        )
        .await
        .expect("DaemonHarness failed to initialize");
        Self {
            core,
            pty,
            workers,
            ratchets,
            cli_probe,
            shutdown_tx,
            debug_task: None,
        }
    }

    pub async fn start_with_debug_api(home: PathBuf, config: DebugApiConfig) -> (Self, SocketAddr) {
        let pty = ScriptedPtyBackend::new();
        let workers = ScriptedWorkerBackend::new();
        let ratchets = ScriptedRatchetRunner::new();
        let cli_probe = StaticCliProbe::default();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (listener, addr) = bind_debug_api_listener(0)
            .await
            .expect("failed to bind debug api listener on 127.0.0.1:0");
        let mut effective_cfg = config;
        effective_cfg.port = addr.port();
        let core = DaemonCore::init(
            SwarmooPaths::from_home(home),
            DaemonDeps {
                pty_backend: Arc::new(pty.clone()),
                worker_backend: Arc::new(workers.clone()),
                ratchet_runner: Arc::new(ratchets.clone()),
                cli_probe: Arc::new(cli_probe.clone()),
                probe_env: Arc::new(OsProbeEnv),
                tunnel_backend: Arc::new(DefaultTunnelBackend),
                remote_bind_addr: Some("127.0.0.1:0".into()),
                options: DaemonOptions {
                    submit_delay: Duration::ZERO,
                    enable_os_inhibit: false,
                    debug_api: effective_cfg.clone(),
                    ..Default::default()
                },
            },
            shutdown_tx.clone(),
        )
        .await
        .expect("DaemonHarness failed to initialize");
        let debug_task = tokio::spawn(run_debug_api_server(
            listener,
            Arc::clone(&core),
            effective_cfg,
            shutdown_rx,
        ));
        (
            Self {
                core,
                pty,
                workers,
                ratchets,
                cli_probe,
                shutdown_tx,
                debug_task: Some(debug_task),
            },
            addr,
        )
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

    pub fn workers(&self) -> &ScriptedWorkerBackend {
        &self.workers
    }

    pub fn ratchets(&self) -> &ScriptedRatchetRunner {
        &self.ratchets
    }

    pub fn cli_probe(&self) -> &StaticCliProbe {
        &self.cli_probe
    }

    pub async fn request(&self, req: IpcRequest) -> IpcResponse {
        self.core.handle_request(req).await
    }

    pub fn request_sync(&self, req: IpcRequest) -> IpcResponse {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.core.handle_request(req))
        })
    }

    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.debug_task.take() {
            let _ = task.await;
        }
        self.core.shutdown().await;
    }
}
