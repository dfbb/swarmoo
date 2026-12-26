use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use swarmoo_core::{
    IpcEvent, IpcFrame, IpcListener, IpcRequest, IpcResponse, SwarmooPaths, read_frame, write_frame,
};
use tokio::sync::{broadcast, watch};

use crate::engine::{DaemonCore, DaemonDeps};

pub async fn run_daemon(paths: SwarmooPaths) -> anyhow::Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let core = DaemonCore::init(paths.clone(), DaemonDeps::default(), shutdown_tx).await?;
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
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {
                let _ = core.dispatch_next_event(Utc::now().timestamp()).await;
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
    core.shutdown().await;
    Ok(())
}

async fn handle_connection(core: Arc<DaemonCore>, mut stream: swarmoo_core::IpcStream) {
    while let Ok(Some(req)) = read_frame::<_, IpcRequest>(&mut stream).await {
        if let IpcRequest::PtyAttach { bot_id, cols, rows } = req {
            handle_pty_stream(core, stream, bot_id, cols, rows).await;
            return;
        }
        let resp = core.handle_request(req).await;
        if write_frame(&mut stream, &resp).await.is_err() {
            return;
        }
    }
}

async fn handle_pty_stream(
    core: Arc<DaemonCore>,
    mut stream: swarmoo_core::IpcStream,
    mut active_bot_id: String,
    cols: u16,
    rows: u16,
) {
    let mut rx = core.subscribe_events();
    let snap = core.pty_snapshot_event(&active_bot_id, cols, rows);
    let resp = if snap.is_some() {
        IpcResponse::Ok(serde_json::json!({ "attached": active_bot_id }))
    } else {
        IpcResponse::Error {
            code: "not_found".into(),
            message: format!("no active PTY for {active_bot_id}"),
        }
    };
    if write_frame(&mut stream, &IpcFrame::Response(resp))
        .await
        .is_err()
    {
        return;
    }
    if let Some(ev) = snap
        && write_frame(&mut stream, &IpcFrame::Event(ev))
            .await
            .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            incoming = read_frame::<_, IpcRequest>(&mut stream) => {
                match incoming {
                    Ok(Some(IpcRequest::PtyAttach { bot_id, cols, rows })) => {
                        active_bot_id = bot_id;
                        let snap = core.pty_snapshot_event(&active_bot_id, cols, rows);
                        let resp = if snap.is_some() {
                            IpcResponse::Ok(serde_json::json!({ "attached": active_bot_id }))
                        } else {
                            IpcResponse::Error {
                                code: "not_found".into(),
                                message: format!("no active PTY for {active_bot_id}"),
                            }
                        };
                        if write_frame(&mut stream, &IpcFrame::Response(resp)).await.is_err() {
                            break;
                        }
                        if let Some(ev) = snap
                            && write_frame(&mut stream, &IpcFrame::Event(ev)).await.is_err()
                        {
                            break;
                        }
                    }
                    Ok(Some(req)) => {
                        let r = core.handle_request(req).await;
                        if write_frame(&mut stream, &IpcFrame::Response(r)).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        let relevant = match &ev {
                            IpcEvent::PtyOutput { bot_id: id, .. }
                            | IpcEvent::PtySnapshot { bot_id: id, .. } => id == &active_bot_id,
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
