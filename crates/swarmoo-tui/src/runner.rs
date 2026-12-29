use std::io;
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
    IpcEvent, IpcRequest, IpcResponse, IpcSession, IpcSessionHandle, SwarmooPaths,
    WorkspaceSnapshot,
};

use crate::app::TuiApp;

const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(16);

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

async fn fetch_snapshot(session: &IpcSessionHandle) -> Result<WorkspaceSnapshot> {
    match session
        .request(IpcRequest::GetSnapshot)
        .await
        .context("failed to fetch workspace snapshot from daemon")?
    {
        IpcResponse::Snapshot(snapshot) => Ok(snapshot),
        IpcResponse::Error { code, message } => {
            bail!("daemon GetSnapshot error ({code}): {message}");
        }
        other => bail!("unexpected GetSnapshot response: {other:?}"),
    }
}

#[cfg(test)]
async fn send_requests(session: &IpcSessionHandle, reqs: &[IpcRequest]) -> Result<()> {
    for req in reqs {
        if let IpcResponse::Error { code, message } = session
            .request(req.clone())
            .await
            .context("failed to send ipc request")?
        {
            tracing::warn!(%code, %message, "daemon returned error response");
        }
    }
    Ok(())
}

async fn send_requests_for_app(
    session: &IpcSessionHandle,
    app: &mut TuiApp,
    reqs: &[IpcRequest],
) -> Result<()> {
    for req in reqs {
        let resp = session
            .request(req.clone())
            .await
            .context("failed to send ipc request")?;
        if let IpcResponse::Error { code, message } = &resp {
            tracing::warn!(%code, %message, "daemon returned error response");
        } else {
            app.apply_response(req, resp);
        }
    }
    Ok(())
}

fn process_ipc_event(app: &mut TuiApp, evt: IpcEvent) -> (bool, bool) {
    let need_refresh = app.needs_snapshot_refresh(&evt);
    app.apply_event(evt);
    (true, need_refresh)
}

async fn refresh_snapshot_if_needed(
    session: &IpcSessionHandle,
    app: &mut TuiApp,
    needed: bool,
) -> Result<bool> {
    if !needed {
        return Ok(false);
    }
    let snapshot = match fetch_snapshot(session).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            tracing::warn!(error = %err, "failed to refresh workspace snapshot");
            return Ok(false);
        }
    };
    let attach_reqs = app.apply_snapshot(&snapshot);
    send_requests_for_app(session, app, &attach_reqs).await?;
    Ok(true)
}

pub async fn run_tui(paths: SwarmooPaths) -> Result<()> {
    let session = IpcSession::connect_or_spawn(&paths)
        .await
        .context("failed to connect to daemon ipc session")?;
    let (handle, mut rx) = session.split();
    handle
        .subscribe_events()
        .await
        .context("failed to subscribe to daemon events")?;
    let snapshot = fetch_snapshot(&handle).await?;

    let _guard = TerminalGuard::enter().context("failed to initialize terminal")?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = RatatuiTerminal::new(backend).context("failed to create ratatui terminal")?;
    let (cols, rows) = size().context("failed to query terminal size")?;

    let mut app = TuiApp::new(cols, rows, snapshot.config.locale);
    let initial_reqs = app.apply_snapshot(&snapshot);
    send_requests_for_app(&handle, &mut app, &initial_reqs).await?;
    terminal.draw(|f| app.render(f)).context("failed to draw frame")?;

    let mut tick = tokio::time::interval(EVENT_POLL_INTERVAL);
    loop {
        let mut dirty = false;
        let mut need_refresh = false;
        tokio::select! {
            maybe_event = rx.recv() => {
                match maybe_event {
                    Some(evt) => {
                        let (ev_dirty, ev_refresh) = process_ipc_event(&mut app, evt);
                        dirty |= ev_dirty;
                        need_refresh |= ev_refresh;
                    }
                    None => {
                        bail!("daemon closed ipc event stream");
                    }
                }
                while let Ok(evt) = rx.try_recv() {
                    let (ev_dirty, ev_refresh) = process_ipc_event(&mut app, evt);
                    dirty |= ev_dirty;
                    need_refresh |= ev_refresh;
                }
                dirty |= refresh_snapshot_if_needed(&handle, &mut app, need_refresh).await?;
            }
            _ = tick.tick() => {
                while poll(Duration::ZERO).context("failed to poll terminal events")? {
                    let event: Event = read().context("failed to read terminal event")?;
                    let reqs = app.handle_event(event);
                    send_requests_for_app(&handle, &mut app, &reqs).await?;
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
        Bot, BotRole, BotState, Config, EngineKind, IpcEvent, IpcFrame, IpcListener, LedgerSummary,
        ModelSlot, QuotaSnapshot, RemoteStatus, read_frame, write_frame,
    };

    use super::*;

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
            active_runs: vec![],
            scope_leases: vec![],
            orchestrations: vec![],
            quota: QuotaSnapshot::default(),
            ledger: LedgerSummary::default(),
            remote: RemoteStatus::default(),
            config: Config::default(),
        }
    }

    #[tokio::test]
    async fn ipc_stream_round_trips_snapshot_attach_events_and_ctrl_c() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let listener = IpcListener::bind(&sock).await.expect("bind listener");

        let server = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept single session");

            let Some(IpcFrame::Request {
                id: id0,
                req: IpcRequest::SubscribeEvents,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected SubscribeEvents");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id: id0,
                    resp: IpcResponse::ack("subscribed"),
                },
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request {
                id: id1,
                req: IpcRequest::GetSnapshot,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected GetSnapshot");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id: id1,
                    resp: IpcResponse::Snapshot(test_snapshot(vec![test_bot(
                        "b1",
                        "Alpha",
                        BotState::Running,
                    )])),
                },
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request { id: id2, req, .. }) =
                read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected PtyAttach");
            };
            assert_eq!(
                req,
                IpcRequest::PtyAttach {
                    bot_id: "b1".into(),
                    cols: 80,
                    rows: 22,
                }
            );
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id: id2,
                    resp: IpcResponse::ack("attached:b1"),
                },
            )
            .await
            .unwrap();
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

            let Some(IpcFrame::Request { id: id3, req, .. }) =
                read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected Ctrl+C PtyInput");
            };
            assert_eq!(
                req,
                IpcRequest::PtyInput {
                    bot_id: "b1".into(),
                    bytes: vec![0x03],
                }
            );
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id: id3,
                    resp: IpcResponse::ack("written:1"),
                },
            )
            .await
            .unwrap();
        });

        let session = IpcSession::connect(&sock).await.expect("connect session");
        let (handle, mut rx) = session.split();
        handle.subscribe_events().await.unwrap();
        let snapshot = fetch_snapshot(&handle).await.unwrap();
        assert_eq!(snapshot.bots.len(), 1);

        let mut app = TuiApp::new(80, 24, snapshot.config.locale);
        let init_reqs = app.apply_snapshot(&snapshot);
        send_requests(&handle, &init_reqs).await.unwrap();

        let ev = rx.recv().await.expect("pty snapshot event");
        assert!(matches!(
            ev,
            IpcEvent::PtySnapshot { ref bot_id, .. } if bot_id == "b1"
        ));

        send_requests(
            &handle,
            &[IpcRequest::PtyInput {
                bot_id: "b1".into(),
                bytes: vec![0x03],
            }],
        )
        .await
        .unwrap();
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn dynamic_bot_discovery_and_done_trigger_snapshot_refresh_and_auto_attach() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("daemon.sock");
        let listener = IpcListener::bind(&sock).await.expect("bind listener");

        let server = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept single session");

            let Some(IpcFrame::Request {
                id,
                req: IpcRequest::SubscribeEvents,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected SubscribeEvents");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::ack("subscribed"),
                },
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request {
                id,
                req: IpcRequest::GetSnapshot,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected GetSnapshot 1");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::Snapshot(test_snapshot(vec![])),
                },
            )
            .await
            .unwrap();

            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::BotStateChanged {
                    bot_id: "b-new".into(),
                    state: BotState::Running,
                }),
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request {
                id,
                req: IpcRequest::GetSnapshot,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected GetSnapshot 2");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::Snapshot(test_snapshot(vec![test_bot(
                        "b-new",
                        "NewBot",
                        BotState::Running,
                    )])),
                },
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request { id, req, .. }) =
                read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected PtyAttach 1");
            };
            assert_eq!(
                req,
                IpcRequest::PtyAttach {
                    bot_id: "b-new".into(),
                    cols: 80,
                    rows: 22,
                }
            );
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::ack("attached:b-new"),
                },
            )
            .await
            .unwrap();

            write_frame(
                &mut stream,
                &IpcFrame::Event(IpcEvent::BotStateChanged {
                    bot_id: "b-new".into(),
                    state: BotState::Done,
                }),
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request {
                id,
                req: IpcRequest::GetSnapshot,
                ..
            }) = read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected GetSnapshot 3");
            };
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::Snapshot(test_snapshot(vec![test_bot(
                        "b-next",
                        "NextBot",
                        BotState::Coding,
                    )])),
                },
            )
            .await
            .unwrap();

            let Some(IpcFrame::Request { id, req, .. }) =
                read_frame::<_, IpcFrame>(&mut stream).await.unwrap()
            else {
                panic!("expected PtyAttach 2");
            };
            assert_eq!(
                req,
                IpcRequest::PtyAttach {
                    bot_id: "b-next".into(),
                    cols: 80,
                    rows: 22,
                }
            );
            write_frame(
                &mut stream,
                &IpcFrame::Response {
                    id,
                    resp: IpcResponse::ack("attached:b-next"),
                },
            )
            .await
            .unwrap();
        });

        let session = IpcSession::connect(&sock).await.expect("connect session");
        let (handle, mut rx) = session.split();
        handle.subscribe_events().await.unwrap();
        let init_snap = fetch_snapshot(&handle).await.unwrap();
        let mut app = TuiApp::new(80, 24, init_snap.config.locale);
        let init_reqs = app.apply_snapshot(&init_snap);
        assert!(init_reqs.is_empty());
        assert_eq!(app.active_bot_id(), None);

        let ev1 = rx.recv().await.expect("ev1");
        let (dirty1, need_refresh1) = process_ipc_event(&mut app, ev1);
        assert!(dirty1);
        assert!(need_refresh1);
        refresh_snapshot_if_needed(&handle, &mut app, need_refresh1)
            .await
            .expect("refresh 1");
        assert_eq!(app.active_bot_id(), Some("b-new"));

        let ev2 = rx.recv().await.expect("ev2");
        let (dirty2, need_refresh2) = process_ipc_event(&mut app, ev2);
        assert!(dirty2);
        assert!(need_refresh2);
        refresh_snapshot_if_needed(&handle, &mut app, need_refresh2)
            .await
            .expect("refresh 2");
        assert_eq!(app.active_bot_id(), Some("b-next"));

        server.await.expect("server task");
    }
}
