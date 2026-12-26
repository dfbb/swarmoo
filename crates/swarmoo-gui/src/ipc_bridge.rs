use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use swarmoo_core::{
    IpcClient, IpcEvent, IpcFrame, IpcRequest, IpcResponse, SwarmooPaths, read_frame, write_frame,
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
    ctrl_tx: UnboundedSender<IpcRequest>,
    stream_tx: UnboundedSender<IpcRequest>,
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
        let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<IpcRequest>();
        let (stream_tx, mut stream_rx) = tokio::sync::mpsc::unbounded_channel::<IpcRequest>();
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
                    let ctrl_sock = sock_for_thread.clone();
                    let ctrl_tx_msg = msg_tx.clone();
                    let ctrl_ctx = ctx.clone();
                    let ctrl_task = tokio::spawn(async move {
                        let mut stream = if let Some(paths) = auto_spawn_paths {
                            match IpcClient::connect_or_spawn(&paths).await {
                                Ok(mut s) => {
                                    send_msg(&ctrl_tx_msg, &ctrl_ctx, BridgeMessage::Connected);
                                    let req = IpcRequest::GetSnapshot;
                                    if let Ok(resp) = IpcClient::send_request(&mut s, &req).await {
                                        send_msg(
                                            &ctrl_tx_msg,
                                            &ctrl_ctx,
                                            BridgeMessage::Response {
                                                request: req,
                                                response: resp,
                                            },
                                        );
                                    }
                                    Some(s)
                                }
                                Err(err) => {
                                    send_msg(
                                        &ctrl_tx_msg,
                                        &ctrl_ctx,
                                        BridgeMessage::Disconnected(err.to_string()),
                                    );
                                    None
                                }
                            }
                        } else {
                            None
                        };

                        while let Some(req) = ctrl_rx.recv().await {
                            if stream.is_none() {
                                match IpcClient::connect(&ctrl_sock).await {
                                    Ok(s) => {
                                        stream = Some(s);
                                        send_msg(&ctrl_tx_msg, &ctrl_ctx, BridgeMessage::Connected);
                                    }
                                    Err(err) => {
                                        send_msg(
                                            &ctrl_tx_msg,
                                            &ctrl_ctx,
                                            BridgeMessage::Disconnected(err.to_string()),
                                        );
                                        continue;
                                    }
                                }
                            }

                            if let Some(s) = stream.as_mut() {
                                match IpcClient::send_request(s, &req).await {
                                    Ok(response) => {
                                        send_msg(
                                            &ctrl_tx_msg,
                                            &ctrl_ctx,
                                            BridgeMessage::Response {
                                                request: req,
                                                response,
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        stream = None;
                                        send_msg(
                                            &ctrl_tx_msg,
                                            &ctrl_ctx,
                                            BridgeMessage::Error(err.to_string()),
                                        );
                                    }
                                }
                            }
                        }
                    });

                    let stream_sock = sock_for_thread;
                    let stream_tx_msg = msg_tx;
                    let stream_ctx = ctx;
                    let stream_task = tokio::spawn(async move {
                        while let Some(first_req) = stream_rx.recv().await {
                            let stream = match IpcClient::connect(&stream_sock).await {
                                Ok(s) => s,
                                Err(err) => {
                                    send_msg(
                                        &stream_tx_msg,
                                        &stream_ctx,
                                        BridgeMessage::Disconnected(err.to_string()),
                                    );
                                    continue;
                                }
                            };
                            let (mut reader, mut writer) = tokio::io::split(stream);
                            let mut in_flight = VecDeque::new();
                            if let Err(err) = write_frame(&mut writer, &first_req).await {
                                send_msg(
                                    &stream_tx_msg,
                                    &stream_ctx,
                                    BridgeMessage::Error(err.to_string()),
                                );
                                continue;
                            }
                            in_flight.push_back(first_req);

                            loop {
                                tokio::select! {
                                    maybe_req = stream_rx.recv() => {
                                        let Some(req) = maybe_req else {
                                            return;
                                        };
                                        if let Err(err) = write_frame(&mut writer, &req).await {
                                            send_msg(
                                                &stream_tx_msg,
                                                &stream_ctx,
                                                BridgeMessage::Error(err.to_string()),
                                            );
                                            break;
                                        }
                                        in_flight.push_back(req);
                                    }
                                    frame_res = read_frame::<_, IpcFrame>(&mut reader) => {
                                        match frame_res {
                                            Ok(Some(IpcFrame::Response(response))) => {
                                                let request = in_flight
                                                    .pop_front()
                                                    .unwrap_or(IpcRequest::Ping);
                                                send_msg(
                                                    &stream_tx_msg,
                                                    &stream_ctx,
                                                    BridgeMessage::Response { request, response },
                                                );
                                            }
                                            Ok(Some(IpcFrame::Event(event))) => {
                                                send_msg(
                                                    &stream_tx_msg,
                                                    &stream_ctx,
                                                    BridgeMessage::Event(event),
                                                );
                                            }
                                            Ok(None) => break,
                                            Err(err) => {
                                                send_msg(
                                                    &stream_tx_msg,
                                                    &stream_ctx,
                                                    BridgeMessage::Error(err.to_string()),
                                                );
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    });

                    let _ = tokio::join!(ctrl_task, stream_task);
                });
            })
            .expect("spawn gui ipc thread");

        Self {
            socket_path,
            ctrl_tx,
            stream_tx,
            rx: msg_rx,
        }
    }

    pub fn send(&self, req: IpcRequest) {
        if matches!(req, IpcRequest::PtyAttach { .. }) {
            let _ = self.stream_tx.send(req);
        } else {
            let _ = self.ctrl_tx.send(req);
        }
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
