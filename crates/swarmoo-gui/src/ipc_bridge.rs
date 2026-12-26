use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use swarmoo_core::{
    IpcClient, IpcEvent, IpcRequest, IpcResponse, IpcSession, IpcSessionHandle, SwarmooPaths,
};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug)]
pub enum BridgeMessage {
    Connected,
    Disconnected(String),
    Response {
        request: IpcRequest,
        response: IpcResponse,
    },
    Event(IpcEvent),
    Error(String),
}

pub struct IpcBridge {
    socket_path: PathBuf,
    req_tx: UnboundedSender<IpcRequest>,
    rx: Receiver<BridgeMessage>,
}

fn repaint(ctx: &Option<egui::Context>) {
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

fn send_msg(tx: &Sender<BridgeMessage>, ctx: &Option<egui::Context>, msg: BridgeMessage) {
    let _ = tx.send(msg);
    repaint(ctx);
}

async fn establish_session(
    socket_path: &PathBuf,
    auto_spawn_paths: Option<&SwarmooPaths>,
    msg_tx: &Sender<BridgeMessage>,
    ctx: &Option<egui::Context>,
) -> Option<IpcSessionHandle> {
    let session = match auto_spawn_paths {
        Some(paths) => IpcSession::connect_or_spawn(paths).await,
        None => IpcSession::connect(socket_path).await,
    };
    let session = match session {
        Ok(s) => s,
        Err(err) => {
            send_msg(msg_tx, ctx, BridgeMessage::Disconnected(err.to_string()));
            return None;
        }
    };
    let (handle, mut event_rx) = session.split();
    let ev_tx = msg_tx.clone();
    let ev_ctx = ctx.clone();
    tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            send_msg(&ev_tx, &ev_ctx, BridgeMessage::Event(ev));
        }
    });

    if let Err(err) = handle.subscribe_events().await {
        send_msg(msg_tx, ctx, BridgeMessage::Error(err.to_string()));
        return None;
    }
    send_msg(msg_tx, ctx, BridgeMessage::Connected);
    Some(handle)
}

impl IpcBridge {
    pub fn spawn(paths: SwarmooPaths, ctx: egui::Context) -> Self {
        Self::spawn_inner(paths.ipc_socket(), Some(paths), Some(ctx))
    }

    pub fn connect_socket(socket_path: PathBuf) -> Self {
        Self::spawn_inner(socket_path, None, None)
    }

    fn spawn_inner(
        socket_path: PathBuf,
        auto_spawn_paths: Option<SwarmooPaths>,
        ctx: Option<egui::Context>,
    ) -> Self {
        let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<IpcRequest>();
        let (msg_tx, msg_rx) = mpsc::channel::<BridgeMessage>();
        let sock_for_thread = socket_path.clone();

        thread::Builder::new()
            .name("swarmoo-gui-ipc".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        send_msg(&msg_tx, &ctx, BridgeMessage::Error(err.to_string()));
                        return;
                    }
                };

                rt.block_on(async move {
                    let mut handle = establish_session(
                        &sock_for_thread,
                        auto_spawn_paths.as_ref(),
                        &msg_tx,
                        &ctx,
                    )
                    .await;

                    if let Some(ref h) = handle
                        && let Ok(resp) = h.request(IpcRequest::GetSnapshot).await
                    {
                        send_msg(
                            &msg_tx,
                            &ctx,
                            BridgeMessage::Response {
                                request: IpcRequest::GetSnapshot,
                                response: resp,
                            },
                        );
                    }

                    while let Some(req) = req_rx.recv().await {
                        if handle.is_none() {
                            handle = establish_session(&sock_for_thread, None, &msg_tx, &ctx).await;
                        }
                        if let Some(ref h) = handle {
                            match h.request(req.clone()).await {
                                Ok(response) => {
                                    send_msg(
                                        &msg_tx,
                                        &ctx,
                                        BridgeMessage::Response {
                                            request: req,
                                            response,
                                        },
                                    );
                                }
                                Err(err) => {
                                    handle = None;
                                    send_msg(&msg_tx, &ctx, BridgeMessage::Error(err.to_string()));
                                }
                            }
                        }
                    }
                });
            })
            .expect("spawn gui ipc thread");

        Self {
            socket_path,
            req_tx,
            rx: msg_rx,
        }
    }

    pub fn send(&self, req: IpcRequest) {
        let _ = self.req_tx.send(req);
    }

    pub fn stop_daemon_sync(&self) -> io::Result<IpcResponse> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(IpcClient::request(&self.socket_path, &IpcRequest::DaemonStop))
    }

    pub fn drain_messages(&self) -> Vec<BridgeMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            out.push(msg);
        }
        out
    }
}
