//! Persistent Cloudflare Quick Tunnel supervisor state machine (pure Cloudflare, zero SSH).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::api::{QuickTunnelCredentials, provision_quick_tunnel};
use crate::cloudflare_attempt::{
    AttemptCtx, CfProgressEvent, CloudflareCursor, CloudflareReady, connect_fresh,
    connect_with_cursor, graceful_close_cloudflare,
};
use crate::discovery::discover_edge_addrs;
use crate::error::TunnelError;
use crate::quic::DEFAULT_HANDSHAKE_TIMEOUT;
use crate::rpc::DEFAULT_RPC_TIMEOUT;
use crate::stream::{TunnelOrigin, serve_data_streams};

const MAX_LOG_MESSAGE_CHARS: usize = 200;

/// Maximum number of candidate Cloudflare edge addresses raced concurrently per batch.
pub const EDGE_RACE_CONCURRENCY: usize = 4;
/// Happy-Eyeballs stagger interval between launching consecutive edge QUIC probes.
pub const EDGE_RACE_STAGGER: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelStage {
    Provisioning,
    DiscoveringEdge,
    ConnectingQuic,
    Registering,
    Backoff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelLogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelLogEntry {
    pub timestamp_secs: u64,
    pub level: TunnelLogLevel,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RemoteTunnelState {
    #[default]
    Disabled,
    Connecting {
        stage: TunnelStage,
        progress_pct: u8,
        detail: String,
    },
    Connected {
        public_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edge_colo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u32>,
    },
    Reconnecting {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_url: Option<String>,
        stage: TunnelStage,
        progress_pct: u8,
        attempt: u32,
        last_error: String,
    },
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_in_secs: Option<u32>,
    },
}

/// Discrete events emitted by the Quick Tunnel supervisor to its host (`swarmoo-daemon`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelEvent {
    StateChanged(RemoteTunnelState),
    Log(TunnelLogEntry),
}

/// Configurable supervisor timings for production and deterministic offline tests.
#[derive(Debug, Clone)]
pub struct SupervisorTimings {
    pub provision_backoff_base: Duration,
    pub provision_429_min_backoff: Duration,
    pub outage_probe_interval: Duration,
    pub outage_retry_in_secs: u32,
    pub reconnect_backoff_base: Duration,
    pub reconnect_max_backoff: Duration,
    pub reprovision_cooldown: Duration,
    pub graceful_unregister_timeout: Duration,
    pub quic_handshake_timeout: Duration,
    pub edge_race_concurrency: usize,
    pub edge_race_stagger: Duration,
    pub rpc_timeout: Duration,
    pub max_reconnect_attempts: u32,
    pub max_provision_failures_before_error: u32,
    pub public_dns_initial_delay: Duration,
    pub public_dns_poll_interval: Duration,
    pub public_dns_timeout: Duration,
}

impl Default for SupervisorTimings {
    fn default() -> Self {
        Self {
            provision_backoff_base: Duration::from_secs(2),
            provision_429_min_backoff: Duration::from_secs(15),
            outage_probe_interval: Duration::from_secs(60),
            outage_retry_in_secs: 60,
            reconnect_backoff_base: Duration::from_secs(1),
            reconnect_max_backoff: Duration::from_secs(60),
            reprovision_cooldown: Duration::from_secs(5),
            graceful_unregister_timeout: Duration::from_secs(2),
            quic_handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            edge_race_concurrency: EDGE_RACE_CONCURRENCY,
            edge_race_stagger: EDGE_RACE_STAGGER,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            max_reconnect_attempts: 3,
            max_provision_failures_before_error: 3,
            public_dns_initial_delay: Duration::from_millis(1200),
            public_dns_poll_interval: Duration::from_millis(1500),
            public_dns_timeout: Duration::from_secs(10),
        }
    }
}

/// Injectable backend seam for provisioning, edge discovery, extra root CA certificates,
/// DNS readiness checks, and test timings.
pub trait TunnelBackend: Send + Sync + 'static {
    fn provision(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<QuickTunnelCredentials, TunnelError>> + Send>>;

    fn discover_edge_addrs(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, TunnelError>> + Send>>;

    /// Optional extra PEM-encoded root CA certificate(s) appended to `RootCertStore`
    /// for verifying test QUIC edge servers without bypassing TLS validation.
    fn extra_root_certs_pem(&self) -> Option<Vec<u8>> {
        None
    }

    fn timings(&self) -> SupervisorTimings {
        SupervisorTimings::default()
    }

    /// Defaults to `false` so hermetic offline tests skip live DNS; [`DefaultTunnelBackend`] returns `true`.
    fn verify_public_dns_enabled(&self) -> bool {
        false
    }

    fn probe_public_hostname_dns(
        &self,
        _hostname: &str,
        _attempt: usize,
    ) -> Pin<Box<dyn Future<Output = Result<bool, TunnelError>> + Send>> {
        Box::pin(async { Ok(true) })
    }
}

/// Production `TunnelBackend` targeting live `api.trycloudflare.com` and Cloudflare Edge.
#[derive(Debug, Default)]
pub struct DefaultTunnelBackend;

impl TunnelBackend for DefaultTunnelBackend {
    fn provision(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<QuickTunnelCredentials, TunnelError>> + Send>> {
        Box::pin(provision_quick_tunnel())
    }

    fn discover_edge_addrs(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, TunnelError>> + Send>> {
        Box::pin(discover_edge_addrs())
    }

    fn verify_public_dns_enabled(&self) -> bool {
        true
    }

    fn probe_public_hostname_dns(
        &self,
        hostname: &str,
        attempt: usize,
    ) -> Pin<Box<dyn Future<Output = Result<bool, TunnelError>> + Send>> {
        let hostname = hostname.to_string();
        Box::pin(async move {
            let ips = crate::discovery::probe_public_hostname_dns(&hostname, attempt).await?;
            Ok(!ips.is_empty())
        })
    }
}

/// Handle controlling a running persistent Quick Tunnel supervisor task.
pub struct QuickTunnelHandle {
    state: Arc<RwLock<RemoteTunnelState>>,
    active_conn: Arc<RwLock<Option<quinn::Connection>>>,
    shutdown_tx: watch::Sender<bool>,
    retry_tx: watch::Sender<u64>,
    task: Option<JoinHandle<()>>,
}

impl QuickTunnelHandle {
    /// Immediately wakes any backoff sleep, 60s outage probe, or parked fatal `Error` state.
    pub fn trigger_retry(&self) {
        self.retry_tx.send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    /// Reads the live QUIC RTT in milliseconds directly from the active `quinn::Connection`.
    pub fn current_rtt_ms(&self) -> Option<u32> {
        let guard = self.active_conn.read().ok()?;
        let conn = guard.as_ref()?;
        Some(u32::try_from(conn.rtt().as_millis()).unwrap_or(u32::MAX))
    }

    /// Returns a snapshot of the current `RemoteTunnelState` (with live RTT injected when connected).
    pub fn state(&self) -> RemoteTunnelState {
        let mut st = self
            .state
            .read()
            .map(|g| g.clone())
            .unwrap_or(RemoteTunnelState::Disabled);
        if let RemoteTunnelState::Connected { rtt_ms, .. } = &mut st
            && let Some(live) = self.current_rtt_ms()
        {
            *rtt_ms = Some(live);
        }
        st
    }

    /// Gracefully shuts down the Quick Tunnel supervisor.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for QuickTunnelHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Spawns the persistent Cloudflare Quick Tunnel supervisor against live Cloudflare infrastructure.
pub fn spawn_quick_tunnel(
    origin: Arc<dyn TunnelOrigin>,
    on_event: Arc<dyn Fn(TunnelEvent) + Send + Sync>,
) -> QuickTunnelHandle {
    spawn_quick_tunnel_with_backend(origin, Arc::new(DefaultTunnelBackend), on_event)
}

/// Spawns the persistent Cloudflare Quick Tunnel supervisor with an injectable `TunnelBackend`.
pub fn spawn_quick_tunnel_with_backend(
    origin: Arc<dyn TunnelOrigin>,
    backend: Arc<dyn TunnelBackend>,
    on_event: Arc<dyn Fn(TunnelEvent) + Send + Sync>,
) -> QuickTunnelHandle {
    let state = Arc::new(RwLock::new(RemoteTunnelState::Disabled));
    let active_conn = Arc::new(RwLock::new(None));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (retry_tx, retry_rx) = watch::channel(0u64);

    let ctx = SupervisorContext {
        origin,
        backend,
        on_event,
        state: Arc::clone(&state),
        active_conn: Arc::clone(&active_conn),
        shutdown_rx,
        retry_rx,
    };

    let task = tokio::spawn(run_supervisor(ctx));

    QuickTunnelHandle {
        state,
        active_conn,
        shutdown_tx,
        retry_tx,
        task: Some(task),
    }
}

struct SupervisorContext {
    origin: Arc<dyn TunnelOrigin>,
    backend: Arc<dyn TunnelBackend>,
    on_event: Arc<dyn Fn(TunnelEvent) + Send + Sync>,
    state: Arc<RwLock<RemoteTunnelState>>,
    active_conn: Arc<RwLock<Option<quinn::Connection>>>,
    shutdown_rx: watch::Receiver<bool>,
    retry_rx: watch::Receiver<u64>,
}

impl SupervisorContext {
    fn set_state(&self, new_state: RemoteTunnelState) {
        let changed = match self.state.write() {
            Ok(mut guard) => {
                if *guard != new_state {
                    *guard = new_state.clone();
                    true
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        if changed {
            (self.on_event)(TunnelEvent::StateChanged(new_state));
        }
    }

    fn log(&self, level: TunnelLogLevel, message: impl AsRef<str>) {
        let entry = TunnelLogEntry {
            timestamp_secs: unix_now_secs(),
            level,
            message: sanitize_log_message(message.as_ref()),
        };
        (self.on_event)(TunnelEvent::Log(entry));
    }

    fn set_active_conn(&self, conn: Option<quinn::Connection>) {
        if let Ok(mut guard) = self.active_conn.write() {
            *guard = conn;
        }
    }

    fn is_shutdown(&self) -> bool {
        *self.shutdown_rx.borrow()
    }

    fn sync_retry_marker(&mut self) {
        let _ = self.retry_rx.borrow_and_update();
    }

    async fn wait_for_retry_or_shutdown(&mut self) -> WaitOutcome {
        loop {
            if self.is_shutdown() {
                return WaitOutcome::Shutdown;
            }
            tokio::select! {
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || self.is_shutdown() {
                        return WaitOutcome::Shutdown;
                    }
                }
                changed = self.retry_rx.changed() => {
                    if changed.is_ok() {
                        return WaitOutcome::ManualRetry;
                    }
                    return WaitOutcome::Shutdown;
                }
            }
        }
    }

    async fn sleep_interruptible(&mut self, delay: Duration) -> WaitOutcome {
        if self.is_shutdown() {
            return WaitOutcome::Shutdown;
        }
        if delay.is_zero() {
            return WaitOutcome::Elapsed;
        }
        let timer = tokio::time::sleep(delay);
        tokio::pin!(timer);
        loop {
            tokio::select! {
                _ = &mut timer => return WaitOutcome::Elapsed,
                changed = self.shutdown_rx.changed() => {
                    if changed.is_err() || self.is_shutdown() {
                        return WaitOutcome::Shutdown;
                    }
                }
                changed = self.retry_rx.changed() => {
                    if changed.is_ok() {
                        return WaitOutcome::ManualRetry;
                    }
                    return WaitOutcome::Shutdown;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Elapsed,
    ManualRetry,
    Shutdown,
}

enum CfReconnectOutcome {
    Reconnected(Box<CloudflareReady>),
    Reprovision,
    Shutdown,
}

async fn run_supervisor(mut ctx: SupervisorContext) {
    let timings = ctx.backend.timings();
    let mut consecutive_failed_cycles: u32 = 0;
    let mut last_error_msg = String::new();

    'supervisor: loop {
        if ctx.is_shutdown() {
            break 'supervisor;
        }

        if consecutive_failed_cycles == 0 {
            ctx.set_state(RemoteTunnelState::Connecting {
                stage: TunnelStage::Provisioning,
                progress_pct: 15,
                detail: "Requesting tunnel from Cloudflare...".to_string(),
            });
        } else {
            ctx.set_state(RemoteTunnelState::Reconnecting {
                public_url: None,
                stage: TunnelStage::Provisioning,
                progress_pct: 15,
                attempt: consecutive_failed_cycles,
                last_error: last_error_msg.clone(),
            });
        }

        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let mut cf_task = tokio::spawn(connect_fresh(
            Arc::clone(&ctx.backend),
            timings.clone(),
            progress_tx,
            ctx.shutdown_rx.clone(),
        ));
        let mut progress_closed = false;

        let attempt_res = loop {
            tokio::select! {
                biased;
                _ = wait_shutdown(&mut ctx.shutdown_rx) => {
                    cf_task.abort();
                    if let Ok(Ok(ready)) = cf_task.await {
                        ready.quic_conn.close();
                        drop(ready.rpc);
                    }
                    break 'supervisor;
                }
                ev = progress_rx.recv(), if !progress_closed => match ev {
                    Some(CfProgressEvent::Stage { stage, progress_pct, detail }) => {
                        if consecutive_failed_cycles == 0 {
                            ctx.set_state(RemoteTunnelState::Connecting { stage, progress_pct, detail });
                        } else {
                            ctx.set_state(RemoteTunnelState::Reconnecting {
                                public_url: None,
                                stage,
                                progress_pct,
                                attempt: consecutive_failed_cycles,
                                last_error: last_error_msg.clone(),
                            });
                        }
                    }
                    Some(CfProgressEvent::Log { level, message }) => ctx.log(level, message),
                    None => progress_closed = true,
                },
                joined = &mut cf_task => break joined,
            }
        };

        while let Ok(ev) = progress_rx.try_recv() {
            match ev {
                CfProgressEvent::Stage {
                    stage,
                    progress_pct,
                    detail,
                } => {
                    if consecutive_failed_cycles == 0 {
                        ctx.set_state(RemoteTunnelState::Connecting {
                            stage,
                            progress_pct,
                            detail,
                        });
                    } else {
                        ctx.set_state(RemoteTunnelState::Reconnecting {
                            public_url: None,
                            stage,
                            progress_pct,
                            attempt: consecutive_failed_cycles,
                            last_error: last_error_msg.clone(),
                        });
                    }
                }
                CfProgressEvent::Log { level, message } => ctx.log(level, message),
            }
        }

        let mut cf_ready = match attempt_res {
            Ok(Ok(ready)) => ready,
            Ok(Err(cf_error)) => {
                if cf_error.is_fatal() {
                    let msg = sanitize_log_message(&cf_error.to_string());
                    ctx.log(TunnelLogLevel::Error, format!("Fatal tunnel error: {msg}"));
                    ctx.set_state(RemoteTunnelState::Error {
                        message: msg,
                        retry_in_secs: None,
                    });
                    match ctx.wait_for_retry_or_shutdown().await {
                        WaitOutcome::Shutdown => break 'supervisor,
                        WaitOutcome::ManualRetry | WaitOutcome::Elapsed => {
                            ctx.log(TunnelLogLevel::Info, "Manual retry requested");
                            consecutive_failed_cycles = 0;
                            continue 'supervisor;
                        }
                    }
                }

                let cf_retry_after = cf_error.retry_after();
                let is_perm_reg = cf_error.is_permanent_registration_error();
                consecutive_failed_cycles = consecutive_failed_cycles.saturating_add(1);
                last_error_msg = sanitize_log_message(&cf_error.to_string());

                if consecutive_failed_cycles >= timings.max_provision_failures_before_error {
                    let is_provision_err = matches!(
                        cf_error,
                        TunnelError::ProvisionHttpStatus { .. }
                            | TunnelError::ProvisionApi { .. }
                            | TunnelError::ProvisionInvalidResponse(_)
                            | TunnelError::ProvisionNetwork(_)
                            | TunnelError::ProvisionTimeout
                    );
                    let prefix = if is_provision_err {
                        "Unable to reach Cloudflare"
                    } else {
                        "Unable to establish Cloudflare tunnel"
                    };
                    let error_msg = sanitize_log_message(&format!("{prefix}: {last_error_msg}"));
                    ctx.log(TunnelLogLevel::Error, &error_msg);
                    ctx.set_state(RemoteTunnelState::Error {
                        message: error_msg,
                        retry_in_secs: Some(timings.outage_retry_in_secs),
                    });
                    let delay = cf_retry_after
                        .map(|d| d.max(timings.outage_probe_interval))
                        .unwrap_or(timings.outage_probe_interval);
                    match ctx.sleep_interruptible(delay).await {
                        WaitOutcome::Shutdown => break 'supervisor,
                        WaitOutcome::ManualRetry => {
                            ctx.log(TunnelLogLevel::Info, "Manual retry requested");
                            consecutive_failed_cycles = 0;
                        }
                        WaitOutcome::Elapsed => {}
                    }
                } else {
                    let delay = if is_perm_reg {
                        ctx.log(
                            TunnelLogLevel::Error,
                            format!(
                                "Registration rejected permanently ({last_error_msg}); re-provisioning"
                            ),
                        );
                        timings.reprovision_cooldown
                    } else {
                        ctx.log(
                            TunnelLogLevel::Warn,
                            format!(
                                "Provisioning failed (attempt {consecutive_failed_cycles}): {last_error_msg}"
                            ),
                        );
                        let exp_shift = consecutive_failed_cycles.saturating_sub(1).min(4);
                        let exp_delay = timings
                            .provision_backoff_base
                            .saturating_mul(1u32 << exp_shift);
                        cf_retry_after
                            .map(|d| d.max(exp_delay))
                            .unwrap_or(exp_delay)
                    };

                    ctx.set_state(RemoteTunnelState::Reconnecting {
                        public_url: None,
                        stage: TunnelStage::Backoff,
                        progress_pct: 15,
                        attempt: consecutive_failed_cycles,
                        last_error: last_error_msg.clone(),
                    });
                    match ctx.sleep_interruptible(delay).await {
                        WaitOutcome::Shutdown => break 'supervisor,
                        WaitOutcome::ManualRetry => {
                            ctx.log(TunnelLogLevel::Info, "Manual retry requested");
                            consecutive_failed_cycles = 0;
                        }
                        WaitOutcome::Elapsed => {}
                    }
                }
                continue 'supervisor;
            }
            Err(join_err) => {
                consecutive_failed_cycles = consecutive_failed_cycles.saturating_add(1);
                last_error_msg = sanitize_log_message(&format!("Cloudflare task failed: {join_err}"));
                ctx.set_state(RemoteTunnelState::Reconnecting {
                    public_url: None,
                    stage: TunnelStage::Backoff,
                    progress_pct: 15,
                    attempt: consecutive_failed_cycles,
                    last_error: last_error_msg.clone(),
                });
                if ctx.sleep_interruptible(timings.provision_backoff_base).await
                    == WaitOutcome::Shutdown
                {
                    break 'supervisor;
                }
                continue 'supervisor;
            }
        };

        consecutive_failed_cycles = 0;
        last_error_msg.clear();
        ctx.sync_retry_marker();

        'cf_active: loop {
            let public_url = cf_ready.cursor.creds.public_url();
            ctx.set_active_conn(Some(cf_ready.quic_conn.inner_connection()));
            ctx.log(
                TunnelLogLevel::Info,
                format!(
                    "Connected via {} (colo {}, RTT {} ms)",
                    cf_ready.edge_addr,
                    cf_ready.edge_colo.as_deref().unwrap_or("unknown"),
                    cf_ready.initial_rtt_ms,
                ),
            );
            ctx.set_state(RemoteTunnelState::Connected {
                public_url,
                edge_colo: cf_ready.edge_colo.clone(),
                rtt_ms: Some(cf_ready.initial_rtt_ms),
            });

            let serve_res = serve_data_streams(
                &cf_ready.quic_conn,
                cf_ready.cursor.creds.hostname.clone(),
                Arc::clone(&ctx.origin),
                ctx.shutdown_rx.clone(),
            )
            .await;

            ctx.set_active_conn(None);

            if ctx.is_shutdown() {
                graceful_close_cloudflare(
                    cf_ready.quic_conn,
                    cf_ready.rpc,
                    timings.graceful_unregister_timeout,
                )
                .await;
                break 'supervisor;
            }

            cf_ready.quic_conn.close();
            drop(cf_ready.rpc);

            let drop_err = match serve_res {
                Ok(()) => TunnelError::QuicConnection("QUIC data loop exited unexpectedly".into()),
                Err(err) => err,
            };

            match fast_reconnect_cloudflare(
                &mut ctx,
                &timings,
                cf_ready.cursor,
                drop_err,
                &mut last_error_msg,
            )
            .await
            {
                CfReconnectOutcome::Reconnected(next_ready) => {
                    cf_ready = *next_ready;
                    continue 'cf_active;
                }
                CfReconnectOutcome::Reprovision => continue 'supervisor,
                CfReconnectOutcome::Shutdown => break 'supervisor,
            }
        }
    }

    ctx.set_active_conn(None);
    ctx.log(TunnelLogLevel::Info, "Cloudflare Quick Tunnel stopped");
    ctx.set_state(RemoteTunnelState::Disabled);
}

async fn fast_reconnect_cloudflare(
    ctx: &mut SupervisorContext,
    timings: &SupervisorTimings,
    mut cursor: CloudflareCursor,
    initial_err: TunnelError,
    last_error_msg: &mut String,
) -> CfReconnectOutcome {
    let public_url = cursor.creds.public_url();
    let mut attempt: u32 = 0;
    let mut pending_err = initial_err;

    loop {
        *last_error_msg = sanitize_log_message(&pending_err.to_string());
        if pending_err.is_permanent_registration_error() {
            ctx.log(
                TunnelLogLevel::Warn,
                format!(
                    "Cloudflare registration permanently rejected ({last_error_msg}); re-provisioning"
                ),
            );
            return CfReconnectOutcome::Reprovision;
        }

        attempt = attempt.saturating_add(1);
        if attempt > timings.max_reconnect_attempts {
            ctx.log(
                TunnelLogLevel::Warn,
                format!(
                    "Cloudflare channel failed after {} retries ({last_error_msg}); re-provisioning",
                    timings.max_reconnect_attempts
                ),
            );
            return CfReconnectOutcome::Reprovision;
        }

        ctx.log(
            TunnelLogLevel::Warn,
            format!(
                "Cloudflare channel interrupted (retry {}/{}): {last_error_msg}",
                attempt, timings.max_reconnect_attempts
            ),
        );

        let exp_shift = attempt.saturating_sub(1).min(4);
        let mut delay = timings
            .reconnect_backoff_base
            .saturating_mul(1u32 << exp_shift)
            .min(timings.reconnect_max_backoff);
        if let Some(advised) = pending_err.retry_after() {
            let clamped = advised
                .max(timings.reconnect_backoff_base)
                .min(timings.reconnect_max_backoff);
            delay = delay.max(clamped);
        }

        ctx.set_state(RemoteTunnelState::Reconnecting {
            public_url: Some(public_url.clone()),
            stage: TunnelStage::Backoff,
            progress_pct: 40,
            attempt,
            last_error: last_error_msg.clone(),
        });

        match ctx.sleep_interruptible(delay).await {
            WaitOutcome::Shutdown => return CfReconnectOutcome::Shutdown,
            WaitOutcome::ManualRetry => ctx.log(TunnelLogLevel::Info, "Manual retry requested"),
            WaitOutcome::Elapsed => {}
        }

        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let backend_ref = Arc::clone(&ctx.backend);
        let mut shutdown_clone = ctx.shutdown_rx.clone();
        let connect_res = {
            let connect_fut = connect_with_cursor(
                &mut cursor,
                AttemptCtx {
                    backend: &backend_ref,
                    timings,
                    progress_tx: &progress_tx,
                    shutdown_rx: &mut shutdown_clone,
                },
                false,
                true,
                u8::try_from(attempt).unwrap_or(u8::MAX),
            );
            tokio::pin!(connect_fut);
            let mut progress_closed = false;
            loop {
                tokio::select! {
                    res = &mut connect_fut => break res,
                    ev = progress_rx.recv(), if !progress_closed => match ev {
                        Some(CfProgressEvent::Stage { stage, progress_pct, .. }) => {
                            ctx.set_state(RemoteTunnelState::Reconnecting {
                                public_url: Some(public_url.clone()),
                                stage,
                                progress_pct,
                                attempt,
                                last_error: last_error_msg.clone(),
                            });
                        }
                        Some(CfProgressEvent::Log { level, message }) => ctx.log(level, message),
                        None => progress_closed = true,
                    },
                }
            }
        };
        drop(progress_tx);
        while let Ok(ev) = progress_rx.try_recv() {
            match ev {
                CfProgressEvent::Stage {
                    stage,
                    progress_pct,
                    ..
                } => {
                    ctx.set_state(RemoteTunnelState::Reconnecting {
                        public_url: Some(public_url.clone()),
                        stage,
                        progress_pct,
                        attempt,
                        last_error: last_error_msg.clone(),
                    });
                }
                CfProgressEvent::Log { level, message } => ctx.log(level, message),
            }
        }

        if ctx.is_shutdown() {
            if let Ok(conn) = connect_res {
                graceful_close_cloudflare(
                    conn.quic_conn,
                    conn.rpc,
                    timings.graceful_unregister_timeout,
                )
                .await;
            }
            return CfReconnectOutcome::Shutdown;
        }

        match connect_res {
            Ok(conn) => {
                return CfReconnectOutcome::Reconnected(Box::new(CloudflareReady {
                    cursor,
                    quic_conn: conn.quic_conn,
                    rpc: conn.rpc,
                    edge_addr: conn.edge_addr,
                    edge_colo: conn.edge_colo,
                    initial_rtt_ms: conn.initial_rtt_ms,
                }));
            }
            Err(err) => pending_err = err,
        }
    }
}

pub(crate) async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Redacts secrets via `swarmoo_core::redact_secrets`, strips newlines/control chars,
/// collapses runs of whitespace, and caps tunnel log messages to `<= 200` chars.
pub fn sanitize_log_message(raw: &str) -> String {
    let redacted = swarmoo_core::redact_secrets(raw);
    let mut cleaned = String::with_capacity(redacted.len().min(MAX_LOG_MESSAGE_CHARS));
    let mut prev_space = false;
    for ch in redacted.chars() {
        let mapped = if ch == '\r' || ch == '\n' || ch == '\t' || ch.is_control() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if cleaned.is_empty() || prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if cleaned.chars().count() >= MAX_LOG_MESSAGE_CHARS {
            break;
        }
        cleaned.push(mapped);
    }
    while cleaned.ends_with(' ') {
        cleaned.pop();
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloudflare_attempt::consume_winning_edge;

    #[test]
    fn test_sanitize_log_message_strips_controls_redacts_secrets_and_caps_length() {
        let noisy = format!("line1\r\nline2\t{}", "a".repeat(250));
        let clean = sanitize_log_message(&noisy);
        assert!(!clean.contains('\n'));
        assert!(!clean.contains('\r'));
        assert!(clean.chars().count() <= MAX_LOG_MESSAGE_CHARS);
        assert!(clean.starts_with("line1 line2 "));

        let leaked = "failed auth token=supersecretvalue1234567890 on https://user:pw123@host.test";
        let redacted = sanitize_log_message(leaked);
        assert!(!redacted.contains("supersecretvalue1234567890"));
        assert!(!redacted.contains("pw123"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn test_consume_winning_edge_preserves_untested_and_losing_order() {
        let addrs: Vec<SocketAddr> = (1..=6)
            .map(|p| format!("127.0.0.1:{}", 7840 + p).parse().unwrap())
            .collect();

        let mut pool = addrs.clone();
        let mut next_idx = 0usize;
        consume_winning_edge(&mut pool, &mut next_idx, 2);
        assert_eq!(next_idx, 1);
        assert_eq!(pool[0], addrs[2]);
        assert_eq!(
            &pool[next_idx..],
            &[addrs[0], addrs[1], addrs[3], addrs[4], addrs[5]]
        );
    }
}
