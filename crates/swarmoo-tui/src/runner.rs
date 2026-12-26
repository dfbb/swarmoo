use std::io;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    poll, read,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, size,
};
use ratatui::Terminal as RatatuiTerminal;
use ratatui::backend::CrosstermBackend;
use swarmoo_core::{
    IpcClient, IpcFrame, IpcRequest, IpcResponse, IpcStream, SwarmooPaths, WorkspaceSnapshot,
    read_frame, write_frame,
};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::mpsc;

use crate::app::TuiApp;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(16);
const IPC_EVENT_BUFFER: usize = 256;

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
    }
}

fn decode_snapshot(resp: IpcResponse) -> Result<WorkspaceSnapshot> {
    match resp {
        IpcResponse::Ok(value) => {
            serde_json::from_value(value).context("failed to decode workspace snapshot")
        }
        IpcResponse::Error { code, message } => {
            bail!("daemon GetSnapshot error ({code}): {message}");
        }
        other => bail!("unexpected GetSnapshot response: {other:?}"),
    }
}

fn split_event_stream(stream: IpcStream) -> (WriteHalf<IpcStream>, mpsc::Receiver<IpcFrame>) {
    let (mut reader, writer): (ReadHalf<IpcStream>, WriteHalf<IpcStream>) = tokio::io::split(stream);
    let (tx, rx) = mpsc::channel(IPC_EVENT_BUFFER);
    tokio::spawn(async move {
        loop {
            match read_frame::<_, IpcFrame>(&mut reader).await {
                Ok(Some(frame)) => {
                    if tx.send(frame).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(error = %err, "ipc event stream read failed");
                    break;
                }
            }
        }
    });
    (writer, rx)
}

async fn send_requests(writer: &mut WriteHalf<IpcStream>, reqs: &[IpcRequest]) -> Result<()> {
    for req in reqs {
        write_frame(writer, req)
            .await
            .context("failed to write ipc request")?;
    }
    Ok(())
}

async fn connect_event_stream(socket_path: &Path) -> Result<(WriteHalf<IpcStream>, mpsc::Receiver<IpcFrame>)> {
    let stream = IpcClient::connect(socket_path)
        .await
        .context("failed to open daemon event stream")?;
    Ok(split_event_stream(stream))
}

fn process_ipc_frame(app: &mut TuiApp, frame: IpcFrame) -> (bool, bool) {
    match frame {
        IpcFrame::Event(evt) => {
            let need_refresh = app.needs_snapshot_refresh(&evt);
            app.apply_event(evt);
            (true, need_refresh)
        }
        IpcFrame::Response(IpcResponse::Error { code, message }) => {
            tracing::warn!(%code, %message, "daemon returned error response");
            (false, false)
        }
        IpcFrame::Response(_) => (false, false),
    }
}

async fn refresh_snapshot_if_needed(
    socket_path: &Path,
    app: &mut TuiApp,
    writer: &mut WriteHalf<IpcStream>,
    needed: bool,
) -> Result<bool> {
    if !needed {
        return Ok(false);
    }
    let resp = match IpcClient::request(socket_path, &IpcRequest::GetSnapshot).await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh workspace snapshot");
            return Ok(false);
        }
    };
    let snapshot = match decode_snapshot(resp) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            tracing::warn!(error = %err, "failed to decode refreshed workspace snapshot");
            return Ok(false);
        }
    };
    let attach_reqs = app.apply_snapshot(&snapshot);
    send_requests(writer, &attach_reqs).await?;
    Ok(true)
}

pub async fn run_tui(paths: SwarmooPaths) -> Result<()> {
    let socket_path = paths.ipc_socket();
    let snap_resp = IpcClient::request_or_spawn(&paths, &IpcRequest::GetSnapshot)
        .await
        .context("failed to fetch workspace snapshot from daemon")?;
    let snapshot = decode_snapshot(snap_resp)?;
    let (mut writer, mut rx) = connect_event_stream(&socket_path).await?;

    let _guard = TerminalGuard::enter().context("failed to initialize terminal")?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = RatatuiTerminal::new(backend).context("failed to create ratatui terminal")?;
    let (cols, rows) = size().context("failed to query terminal size")?;

    let mut app = TuiApp::new(cols, rows, snapshot.config.locale);
    let initial_reqs = app.apply_snapshot(&snapshot);
    send_requests(&mut writer, &initial_reqs).await?;
    terminal.draw(|f| app.render(f)).context("failed to draw frame")?;

    let mut tick = tokio::time::interval(EVENT_POLL_INTERVAL);
    loop {
        let mut dirty = false;
        let mut need_refresh = false;
        tokio::select! {
            maybe_frame = rx.recv() => {
                match maybe_frame {
                    Some(frame) => {
                        let (frame_dirty, frame_refresh) = process_ipc_frame(&mut app, frame);
                        dirty |= frame_dirty;
                        need_refresh |= frame_refresh;
                    }
                    None => {
                        bail!("daemon closed ipc event stream");
                    }
                }
                while let Ok(frame) = rx.try_recv() {
                    let (frame_dirty, frame_refresh) = process_ipc_frame(&mut app, frame);
                    dirty |= frame_dirty;
                    need_refresh |= frame_refresh;
                }
                dirty |= refresh_snapshot_if_needed(&socket_path, &mut app, &mut writer, need_refresh).await?;
            }
            _ = tick.tick() => {
                while poll(Duration::ZERO).context("failed to poll terminal events")? {
                    let event: Event = read().context("failed to read terminal event")?;
                    let reqs = app.handle_event(event);
                    send_requests(&mut writer, &reqs).await?;
                    dirty = true;
                    if app.should_quit() {
                        break;
                    }
                }
            }
        }

        if app.should_quit() {
            break;
        }
        if dirty {
            terminal
                .draw(|f| app.render(f))
                .context("failed to draw frame")?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use swarmoo_core::{
        Bot, BotRole, BotState, Config, EngineKind, IpcEvent, IpcListener, LedgerSummary,
        ModelSlot, QuotaSnapshot, RemoteStatus,
    };

    use super::*;

    #[tokio::test]
    async fn ipc_stream_round_trips_snapshot_attach_events_and_ctrl_c() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let listener = IpcListener::bind(&sock).await.expect("bind listener");

        let server = tokio::spawn(async move {
            // Connection 1: GetSnapshot -> bare IpcResponse
            let mut snap_conn = listener.accept().await.expect("accept snap");
            let req: IpcRequest = read_frame(&mut snap_conn).await.unwrap().unwrap();
            assert_eq!(req, IpcRequest::GetSnapshot);
            let snapshot = WorkspaceSnapshot {
                projects: vec![],
                bots: vec![Bot {
                    id: "b1".into(),
                    project_id: "p1".into(),
                    nickname: "Alpha".into(),
                    avatar_id: "a1".into(),
                    engine: EngineKind::ClaudeCode,
                    role: BotRole::Worker,
                    model_slot: ModelSlot::Coder,
                    safety_mode: None,
                    account_profile: None,
                    mcp_enabled: true,
                    state: BotState::Running,
                    worktree_path: None,
                    bare_profile: false,
                }],
                tasks: vec![],
                user_inbox: vec![],
                quota: QuotaSnapshot::default(),
                ledger: LedgerSummary::default(),
                remote: RemoteStatus::default(),
                config: Config::default(),
            };
            write_frame(
                &mut snap_conn,
                &IpcResponse::Ok(serde_json::to_value(snapshot).unwrap()),
            )
            .await
            .unwrap();

            // Connection 2: PtyAttach stream -> IpcFrame events + read Ctrl+C PtyInput
            let mut stream = listener.accept().await.expect("accept stream");
            let attach: IpcRequest = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(
                attach,
                IpcRequest::PtyAttach {
                    bot_id: "b1".into(),
                    cols: 80,
                    rows: 22,
                }
            );
            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::PtySnapshot {
                    bot_id: "b1".into(),
                    cols: 80,
                    rows: 22,
                    vt_replay: b"ready".to_vec(),
                }),
            )
            .await
            .unwrap();
            let input: IpcRequest = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(
                input,
                IpcRequest::PtyInput {
                    bot_id: "b1".into(),
                    bytes: vec![0x03],
                }
            );
        });

        let snap_resp = IpcClient::request(&sock, &IpcRequest::GetSnapshot)
            .await
            .expect("request snapshot");
        let snapshot = decode_snapshot(snap_resp).expect("decode snapshot");
        assert_eq!(snapshot.bots.len(), 1);

        let (mut writer, mut rx) = connect_event_stream(&sock).await.expect("event stream");
        let mut app = TuiApp::new(80, 24, snapshot.config.locale);
        let init_reqs = app.apply_snapshot(&snapshot);
        send_requests(&mut writer, &init_reqs).await.unwrap();

        let frame = rx.recv().await.expect("pty snapshot frame");
        assert!(matches!(
            frame,
            IpcFrame::Event(IpcEvent::PtySnapshot { ref bot_id, .. }) if bot_id == "b1"
        ));

        send_requests(
            &mut writer,
            &[IpcRequest::PtyInput {
                bot_id: "b1".into(),
                bytes: vec![0x03],
            }],
        )
        .await
        .unwrap();
        server.await.expect("server task");
    }

    fn test_bot(id: &str, nickname: &str, state: BotState) -> Bot {
        Bot {
            id: id.into(),
            project_id: "p1".into(),
            nickname: nickname.into(),
            avatar_id: "a1".into(),
            engine: EngineKind::ClaudeCode,
            role: BotRole::Worker,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: None,
            mcp_enabled: true,
            state,
            worktree_path: None,
            bare_profile: false,
        }
    }

    fn test_snapshot(bots: Vec<Bot>) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            projects: vec![],
            bots,
            tasks: vec![],
            user_inbox: vec![],
            quota: QuotaSnapshot::default(),
            ledger: LedgerSummary::default(),
            remote: RemoteStatus::default(),
            config: Config::default(),
        }
    }

    #[tokio::test]
    async fn dynamic_bot_discovery_and_done_trigger_snapshot_refresh_and_auto_attach() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let listener = IpcListener::bind(&sock).await.expect("bind listener");

        let server = tokio::spawn(async move {
            // 1. Initial empty snapshot on startup
            let mut snap1 = listener.accept().await.expect("accept snap1");
            let req: IpcRequest = read_frame(&mut snap1).await.unwrap().unwrap();
            assert_eq!(req, IpcRequest::GetSnapshot);
            write_frame(
                &mut snap1,
                &IpcResponse::Ok(serde_json::to_value(test_snapshot(vec![])).unwrap()),
            )
            .await
            .unwrap();

            // 2. Event stream emits BotStateChanged for unknown newly-spawned bot "b-new"
            let mut stream = listener.accept().await.expect("accept stream");
            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::BotStateChanged {
                    bot_id: "b-new".into(),
                    state: BotState::Running,
                }),
            )
            .await
            .unwrap();

            // 3. Client refreshes snapshot -> server returns "b-new"
            let mut snap2 = listener.accept().await.expect("accept snap2");
            let req: IpcRequest = read_frame(&mut snap2).await.unwrap().unwrap();
            assert_eq!(req, IpcRequest::GetSnapshot);
            write_frame(
                &mut snap2,
                &IpcResponse::Ok(
                    serde_json::to_value(test_snapshot(vec![test_bot(
                        "b-new",
                        "NewBot",
                        BotState::Running,
                    )]))
                    .unwrap(),
                ),
            )
            .await
            .unwrap();

            // 4. Client auto-attaches to "b-new"
            let attach1: IpcRequest = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(
                attach1,
                IpcRequest::PtyAttach {
                    bot_id: "b-new".into(),
                    cols: 80,
                    rows: 22,
                }
            );

            // 5. Known bot transitions to Done -> triggers refresh even when bot_id is known
            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::BotStateChanged {
                    bot_id: "b-new".into(),
                    state: BotState::Done,
                }),
            )
            .await
            .unwrap();

            let mut snap3 = listener.accept().await.expect("accept snap3");
            let req: IpcRequest = read_frame(&mut snap3).await.unwrap().unwrap();
            assert_eq!(req, IpcRequest::GetSnapshot);
            write_frame(
                &mut snap3,
                &IpcResponse::Ok(
                    serde_json::to_value(test_snapshot(vec![test_bot(
                        "b-next",
                        "NextBot",
                        BotState::Coding,
                    )]))
                    .unwrap(),
                ),
            )
            .await
            .unwrap();

            // 6. Client auto-attaches to replacement bot "b-next"
            let attach2: IpcRequest = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(
                attach2,
                IpcRequest::PtyAttach {
                    bot_id: "b-next".into(),
                    cols: 80,
                    rows: 22,
                }
            );
        });

        let init_resp = IpcClient::request(&sock, &IpcRequest::GetSnapshot)
            .await
            .expect("initial snapshot");
        let init_snap = decode_snapshot(init_resp).expect("decode initial snapshot");
        let mut app = TuiApp::new(80, 24, init_snap.config.locale);
        let init_reqs = app.apply_snapshot(&init_snap);
        assert!(init_reqs.is_empty());
        assert_eq!(app.active_bot_id(), None);

        let (mut writer, mut rx) = connect_event_stream(&sock).await.expect("event stream");

        // Handle unknown BotStateChanged -> refresh & attach "b-new"
        let f1 = rx.recv().await.expect("f1");
        let (dirty1, need_refresh1) = process_ipc_frame(&mut app, f1);
        assert!(dirty1);
        assert!(need_refresh1);
        refresh_snapshot_if_needed(&sock, &mut app, &mut writer, need_refresh1)
            .await
            .expect("refresh 1");
        assert_eq!(app.active_bot_id(), Some("b-new"));

        // Handle Done BotStateChanged -> refresh & attach "b-next"
        let f2 = rx.recv().await.expect("f2");
        let (dirty2, need_refresh2) = process_ipc_frame(&mut app, f2);
        assert!(dirty2);
        assert!(need_refresh2);
        refresh_snapshot_if_needed(&sock, &mut app, &mut writer, need_refresh2)
            .await
            .expect("refresh 2");
        assert_eq!(app.active_bot_id(), Some("b-next"));

        server.await.expect("server task");
    }
}
