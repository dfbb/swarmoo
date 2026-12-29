use std::sync::Arc;
use std::time::Duration;

use swarmoo_core::{
    IpcEvent, IpcFrame, IpcListener, IpcRequest, IpcResponse, SwarmooPaths, read_frame, write_frame,
};
use tokio::sync::{broadcast, watch};

use crate::core::{DaemonCore, DaemonDeps, DaemonOptions};

pub async fn run_daemon(paths: SwarmooPaths) -> anyhow::Result<()> {
    run_daemon_with_options(paths, DaemonOptions::default()).await
}

pub async fn run_daemon_with_options(
    paths: SwarmooPaths,
    options: DaemonOptions,
) -> anyhow::Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let deps = DaemonDeps {
        options,
        ..Default::default()
    };
    let core = DaemonCore::init(paths, deps, shutdown_tx).await?;
    run_server_loop(core, shutdown_rx).await
}

pub async fn run_daemon_with_deps(
    paths: SwarmooPaths,
    deps: DaemonDeps,
    shutdown_rx: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let (shutdown_tx, _) = watch::channel(false);
    let core = DaemonCore::init(paths, deps, shutdown_tx).await?;
    run_server_loop(core, shutdown_rx).await
}

pub async fn run_server_loop(
    core: Arc<DaemonCore>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let listener = IpcListener::bind(&core.paths().ipc_socket()).await?;
    let debug_api_cfg = core.debug_api_config().clone();
    let debug_api_port_file = core.paths().home().join("debug-api.port");
    let debug_api_task = if debug_api_cfg.port > 0 {
        match crate::debug_api::bind_debug_api_listener(debug_api_cfg.port).await {
            Ok((http_listener, addr)) => {
                let _ = std::fs::write(&debug_api_port_file, addr.port().to_string());
                let mut cfg = debug_api_cfg;
                cfg.port = addr.port();
                Some(tokio::spawn(crate::debug_api::run_debug_api_server(
                    http_listener,
                    Arc::clone(&core),
                    cfg,
                    shutdown_rx.clone(),
                )))
            }
            Err(err) => {
                eprintln!(
                    "swarmoo warning: failed to bind Local Web Debug API on 127.0.0.1:{}: {err}",
                    debug_api_cfg.port
                );
                None
            }
        }
    } else {
        None
    };

    let mut maintenance = tokio::time::interval(core.maintenance_interval());
    maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Kick once on boot so any persisted Pending/ReadyForReview tasks dispatch immediately.
    core.notify_scheduler();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = core.scheduler_notify().notified() => {
                core.dispatch_scheduler(core.now_utc_ts()).await;
            }
            _ = maintenance.tick() => {
                core.maintenance_tick(core.now_utc_ts()).await;
            }
            accepted = listener.accept() => {
                let Ok(stream) = accepted else {
                    continue;
                };
                let core_conn = Arc::clone(&core);
                tokio::spawn(async move {
                    handle_connection(core_conn, stream).await;
                });
            }
        }
    }
    if let Some(task) = debug_api_task {
        let _ = std::fs::remove_file(&debug_api_port_file);
        if tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .is_err()
        {
            eprintln!("swarmoo warning: Local Web Debug API task did not exit within 2s");
        }
    }
    core.shutdown().await;
    Ok(())
}

async fn handle_connection(core: Arc<DaemonCore>, mut stream: swarmoo_core::IpcStream) {
    let mut rx = core.subscribe_events();
    let mut subscribed = false;
    let mut active_bot_id: Option<String> = None;
    let mut active_run_id: Option<String> = None;

    loop {
        tokio::select! {
            incoming = read_frame::<_, IpcFrame>(&mut stream) => {
                match incoming {
                    Ok(Some(IpcFrame::Request { id, req, worker_token })) => {
                        match req {
                            IpcRequest::SubscribeEvents => {
                                subscribed = true;
                                let resp = IpcResponse::ack("subscribed");
                                if write_frame(&mut stream, &IpcFrame::Response { id, resp }).await.is_err() {
                                    break;
                                }
                            }
                            IpcRequest::PtyAttach { bot_id, cols, rows } => {
                                subscribed = true;
                                active_bot_id = Some(bot_id.clone());
                                let snap = core.pty_snapshot_event(&bot_id, cols, rows);
                                let resp = if snap.is_some() {
                                    IpcResponse::ack(format!("attached:{bot_id}"))
                                } else {
                                    IpcResponse::Error {
                                        code: "not_found".into(),
                                        message: format!("no active PTY for {bot_id}"),
                                    }
                                };
                                if write_frame(&mut stream, &IpcFrame::Response { id, resp }).await.is_err() {
                                    break;
                                }
                                if let Some(ev) = snap
                                    && write_frame(&mut stream, &IpcFrame::Event(ev)).await.is_err()
                                {
                                    break;
                                }
                            }
                            IpcRequest::WorkerTerminalAttach { run_id, .. } => {
                                subscribed = true;
                                active_run_id = Some(run_id.clone());
                                let snap = core.worker_snapshot_event(&run_id);
                                let resp = if snap.is_some() {
                                    IpcResponse::ack(format!("attached_worker:{run_id}"))
                                } else {
                                    IpcResponse::Error {
                                        code: "not_found".into(),
                                        message: format!("no terminal stream for worker run: {run_id}"),
                                    }
                                };
                                if write_frame(&mut stream, &IpcFrame::Response { id, resp }).await.is_err() {
                                    break;
                                }
                                if let Some(ev) = snap
                                    && write_frame(&mut stream, &IpcFrame::Event(ev)).await.is_err()
                                {
                                    break;
                                }
                            }
                            other => {
                                let resp = core
                                    .handle_request_with_token(other, worker_token.as_deref())
                                    .await;
                                if write_frame(&mut stream, &IpcFrame::Response { id, resp }).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                }
            }
            event = rx.recv(), if subscribed => {
                match event {
                    Ok(ev) => {
                        let relevant = match &ev {
                            IpcEvent::PtyOutput { bot_id: id, .. }
                            | IpcEvent::PtySnapshot { bot_id: id, .. } => {
                                active_bot_id.as_deref() == Some(id.as_str())
                            }
                            IpcEvent::WorkerOutput { run_id: id, .. }
                            | IpcEvent::WorkerSnapshot { run_id: id, .. } => {
                                active_run_id.as_deref() == Some(id.as_str())
                            }
                            _ => true,
                        };
                        if relevant && write_frame(&mut stream, &IpcFrame::Event(ev)).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}
