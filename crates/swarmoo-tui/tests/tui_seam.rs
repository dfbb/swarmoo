use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal as RatatuiTerminal;
use ratatui::backend::{Backend, TestBackend};
use ratatui::style::Color;
use swarmoo_core::{
    Bot, BotRole, BotState, Config, EngineKind, IpcEvent, IpcRequest, LedgerSummary, Locale,
    ModelSlot, QuotaSnapshot, RemoteStatus, WorkerRunRecord, WorkerRunRole, WorkerRunStatus,
    WorkspaceSnapshot,
};
use swarmoo_tui::TuiApp;
use unicode_width::UnicodeWidthStr;

fn make_bot(id: &str, nickname: &str, state: BotState) -> Bot {
    Bot {
        id: id.into(),
        project_id: "proj-1".into(),
        nickname: nickname.into(),
        avatar_id: "avatar-1".into(),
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

fn make_snapshot(bots: Vec<Bot>) -> WorkspaceSnapshot {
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

fn row_text(backend: &TestBackend, y: u16) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    let mut skip = 0usize;
    for x in 0..buf.area.width {
        let sym = buf.cell((x, y)).expect("cell in bounds").symbol();
        if skip > 0 {
            skip -= 1;
            continue;
        }
        out.push_str(sym);
        skip = UnicodeWidthStr::width(sym).saturating_sub(1);
    }
    out
}

#[test]
fn renders_vt_snapshot_output_colors_cursor_and_ten_state_badges() {
    let all_states = [
        (BotState::Idle, "Idle"),
        (BotState::Thinking, "Thinking"),
        (BotState::Coding, "Coding"),
        (BotState::Running, "Running"),
        (BotState::Communicating, "Communicating"),
        (BotState::Reviewing, "Reviewing"),
        (BotState::WaitingHuman, "Waiting Human"),
        (BotState::Done, "Done"),
        (BotState::Error, "Error"),
        (BotState::Sleeping, "Sleeping"),
    ];

    // Wide terminal so all 10 bot badges fit in the tab bar simultaneously.
    let width = 220u16;
    let height = 10u16;
    let bots: Vec<Bot> = all_states
        .iter()
        .enumerate()
        .map(|(i, (state, _))| make_bot(&format!("b{i}"), &format!("B{i}"), *state))
        .collect();

    let mut app = TuiApp::new(width, height, Locale::En);
    let _reqs = app.apply_snapshot(&make_snapshot(bots));

    // Feed snapshot with 24-bit red foreground & blue background text, then output delta.
    app.apply_event(IpcEvent::PtySnapshot {
        bot_id: "b0".into(),
        cols: width,
        rows: height - 2,
        vt_replay: b"\x1b[38;2;255;10;20;48;2;10;20;200mHi\x1b[0m".to_vec(),
    });
    app.apply_event(IpcEvent::PtyOutput {
        bot_id: "b0".into(),
        seq: 1,
        data: b"!".to_vec(),
    });
    // Live state transition updates the badge on the tab bar.
    app.apply_event(IpcEvent::BotStateChanged {
        bot_id: "b0".into(),
        state: BotState::Coding,
    });

    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw");

    let top = row_text(terminal.backend(), 0);
    assert!(top.contains("Bots"), "expected Bots prefix in top bar: {top}");
    for (i, (_, label)) in all_states.iter().enumerate() {
        let expected_label = if i == 0 { "Coding" } else { label };
        assert!(
            top.contains(expected_label),
            "expected state badge {expected_label:?} in top bar: {top}"
        );
    }

    let pty_row = row_text(terminal.backend(), 1);
    assert!(pty_row.starts_with("Hi!"), "expected VT cell text 'Hi!': {pty_row:?}");

    let cell_h = terminal.backend().buffer().cell((0, 1)).expect("H cell");
    assert_eq!(cell_h.fg, Color::Rgb(255, 10, 20));
    assert_eq!(cell_h.bg, Color::Rgb(10, 20, 200));

    let cell_bang = terminal.backend().buffer().cell((2, 1)).expect("! cell");
    assert_eq!(cell_bang.symbol(), "!");

    let cursor = terminal.backend_mut().get_cursor_position().expect("cursor");
    assert_eq!((cursor.x, cursor.y), (3, 1));
}

#[test]
fn keyboard_and_mouse_switch_active_bot_and_emit_pty_attach() {
    let width = 80u16;
    let height = 10u16;
    let mut app = TuiApp::new(width, height, Locale::En);
    let attach = app.apply_snapshot(&make_snapshot(vec![
        make_bot("b1", "Alpha", BotState::Idle),
        make_bot("b2", "Beta", BotState::Coding),
        make_bot("b3", "Gamma", BotState::Reviewing),
    ]));
    assert_eq!(
        attach,
        vec![IpcRequest::PtyAttach {
            bot_id: "b1".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Alt+Right switches b1 -> b2
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::ALT,
    )));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyAttach {
            bot_id: "b2".into(),
            cols: width,
            rows: height - 2,
        }]
    );
    assert_eq!(app.active_bot_id(), Some("b2"));

    // Alt+Left wraps b2 -> b1, then wraps b1 -> b3
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Left,
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_bot_id(), Some("b1"));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyAttach {
            bot_id: "b1".into(),
            cols: width,
            rows: height - 2,
        }]
    );
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Left,
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_bot_id(), Some("b3"));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyAttach {
            bot_id: "b3".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Alt+2 jumps directly to Beta (b2)
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('2'),
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_bot_id(), Some("b2"));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyAttach {
            bot_id: "b2".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Render and click directly on Gamma's rendered tab label in row 0.
    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw");
    let top = row_text(terminal.backend(), 0);
    let gamma_col = top.find("Gamma").expect("Gamma tab visible") as u16;
    let reqs = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: gamma_col,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.active_bot_id(), Some("b3"));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyAttach {
            bot_id: "b3".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Verify rendered active tab reflects Gamma's own PTY content rather than b1/b2.
    app.apply_event(IpcEvent::PtySnapshot {
        bot_id: "b3".into(),
        cols: width,
        rows: height - 2,
        vt_replay: b"gamma-screen".to_vec(),
    });
    terminal.draw(|f| app.render(f)).expect("redraw");
    assert!(row_text(terminal.backend(), 1).starts_with("gamma-screen"));

    // Ctrl+Q quits cleanly.
    assert!(!app.should_quit());
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
    )));
    assert!(reqs.is_empty());
    assert!(app.should_quit());
}

#[test]
fn pty_input_ctrl_c_resize_paste_and_wheel_scrollback_work() {
    let width = 60u16;
    let height = 6u16; // top=1, pty=4, footer=1
    let mut app = TuiApp::new(width, height, Locale::En);
    let _ = app.apply_snapshot(&make_snapshot(vec![make_bot("b1", "Alpha", BotState::Running)]));

    // Enable application cursor keys (DECCKM) and bracketed paste, emit 12 lines so scrollback holds earlier lines.
    let mut replay = b"\x1b[?1h\x1b[?2004h".to_vec();
    for i in 1..=12 {
        replay.extend_from_slice(format!("line-{i:02}\r\n").as_bytes());
    }
    app.apply_event(IpcEvent::PtySnapshot {
        bot_id: "b1".into(),
        cols: width,
        rows: height - 2,
        vt_replay: replay,
    });

    // Regular typing emits raw UTF-8 PtyInput.
    assert_eq!(
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        ))),
        vec![IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: b"a".to_vec(),
        }]
    );

    // Ctrl+C emits raw 0x03 hard interrupt and NEVER quits the TUI.
    assert_eq!(
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ))),
        vec![IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: vec![0x03],
        }]
    );
    assert!(!app.should_quit());

    // Application cursor Up key syncs from local Terminal state (\x1bOA).
    assert_eq!(
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Up,
            KeyModifiers::NONE,
        ))),
        vec![IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: b"\x1bOA".to_vec(),
        }]
    );

    // Bracketed paste wraps pasted text using local Terminal mode.
    assert_eq!(
        app.handle_event(Event::Paste("ls -la".into())),
        vec![IpcRequest::PtyInput {
            bot_id: "b1".into(),
            bytes: b"\x1b[200~ls -la\x1b[201~".to_vec(),
        }]
    );

    // Render first so pty_area matches the TestBackend viewport, then scroll up with mouse wheel.
    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw bottom");
    assert!(row_text(terminal.backend(), 1).starts_with("line-10"));

    // Scroll up inside PTY pane (row 2).
    let reqs = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 5,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(reqs.is_empty());
    terminal.draw(|f| app.render(f)).expect("draw scrolled up");
    assert!(
        row_text(terminal.backend(), 1).starts_with("line-07"),
        "expected scrolled viewport to show line-07: {:?}",
        row_text(terminal.backend(), 1)
    );
    assert!(
        row_text(terminal.backend(), height - 1).contains("+3"),
        "expected scroll indicator in footer: {:?}",
        row_text(terminal.backend(), height - 1)
    );

    // Scrolling down returns cleanly to the bottom (clamped at 0).
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 5,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 5,
        row: 2,
        modifiers: KeyModifiers::NONE,
    }));
    terminal.draw(|f| app.render(f)).expect("draw back at bottom");
    assert!(row_text(terminal.backend(), 1).starts_with("line-10"));

    // Resize emits PtyResize with inner PTY dimensions (cols, rows - 2).
    let reqs = app.handle_event(Event::Resize(100, 30));
    assert_eq!(
        reqs,
        vec![IpcRequest::PtyResize {
            bot_id: "b1".into(),
            cols: 100,
            rows: 28,
        }]
    );
}

#[test]
fn bilingual_toggle_switches_labels_and_bot_state_badges_between_en_and_zh() {
    let width = 100u16;
    let height = 8u16;
    let mut app = TuiApp::new(width, height, Locale::En);
    let _ = app.apply_snapshot(&make_snapshot(vec![
        make_bot("b1", "Alpha", BotState::Coding),
        make_bot("b2", "Beta", BotState::WaitingHuman),
    ]));

    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw en");

    let top_en = row_text(terminal.backend(), 0);
    assert!(top_en.contains("Bots"), "expected EN Bots: {top_en}");
    assert!(top_en.contains("Coding"), "expected EN Coding: {top_en}");
    assert!(top_en.contains("Waiting Human"), "expected EN Waiting Human: {top_en}");
    assert!(top_en.contains("[EN]"), "expected EN badge: {top_en}");

    // Toggle EN -> ZH via Alt+L
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('l'),
        KeyModifiers::ALT,
    )));
    assert!(reqs.is_empty());
    terminal.draw(|f| app.render(f)).expect("draw zh");

    let top_zh = row_text(terminal.backend(), 0);
    let footer_zh = row_text(terminal.backend(), height - 1);
    assert!(top_zh.contains("机器人"), "expected ZH 机器人: {top_zh}");
    assert!(top_zh.contains("编码中"), "expected ZH 编码中: {top_zh}");
    assert!(top_zh.contains("等待人类"), "expected ZH 等待人类: {top_zh}");
    assert!(top_zh.contains("[中文]"), "expected ZH badge: {top_zh}");
    assert!(footer_zh.contains("退出"), "expected ZH footer: {footer_zh}");

    // Toggle ZH -> EN via mouse click on rendered [中文] badge.
    let badge_col = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .take(width as usize)
        .rposition(|c| c.symbol() == "中")
        .expect("中文 badge cell") as u16;
    let reqs = app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: badge_col,
        row: 0,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(reqs.is_empty());
    terminal.draw(|f| app.render(f)).expect("draw en again");

    let top_en2 = row_text(terminal.backend(), 0);
    assert!(top_en2.contains("Bots"), "expected EN Bots again: {top_en2}");
    assert!(top_en2.contains("Waiting Human"), "expected EN Waiting Human again: {top_en2}");
    assert!(top_en2.contains("[EN]"), "expected EN badge again: {top_en2}");
}

#[test]
fn exposes_canonical_run_tui_entrypoint_signature() {
    fn assert_sig<F, Fut>(_f: F)
    where
        F: Fn(swarmoo_core::SwarmooPaths) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
    }
    assert_sig(swarmoo_tui::run_tui);
}

#[test]
fn worker_run_tabs_attach_read_only_and_render_projected_output() {
    let width = 100u16;
    let height = 8u16;
    let run = WorkerRunRecord {
        id: "run-abcdef123456".into(),
        project_id: "proj-1".into(),
        task_id: "task-1".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: Some("gpt-test".into()),
        effort: None,
        cli_session_id: Some("sid-1".into()),
        worktree_path: "/tmp/wt".into(),
        branch: Some("swarmoo/task-1".into()),
        bundle_hash: "a".repeat(64),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 10,
        output_tokens: 20,
        fallback_warning: None,
        error_summary: None,
        started_at: 1,
        finished_at: None,
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    };
    let mut snapshot = make_snapshot(vec![make_bot("b1", "Admin", BotState::Idle)]);
    snapshot.active_runs = vec![run.clone()];

    let mut app = TuiApp::new(width, height, Locale::En);
    let init = app.apply_snapshot(&snapshot);
    assert_eq!(
        init,
        vec![IpcRequest::PtyAttach {
            bot_id: "b1".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Alt+2 selects the read-only Worker Run tab and emits WorkerTerminalAttach.
    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('2'),
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_bot_id(), None);
    assert_eq!(app.active_run_id(), Some("run-abcdef123456"));
    assert_eq!(
        reqs,
        vec![IpcRequest::WorkerTerminalAttach {
            run_id: "run-abcdef123456".into(),
            cols: width,
            rows: height - 2,
        }]
    );

    // Typing, Ctrl+C, Paste, and Resize on a Worker Run tab MUST NOT emit PtyInput or PtyResize.
    assert!(
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        )))
        .is_empty()
    );
    assert!(
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
        .is_empty()
    );
    assert!(app.handle_event(Event::Paste("rm -rf /".into())).is_empty());
    assert!(app.handle_event(Event::Resize(120, 30)).is_empty());

    // Stream snapshot + delta + status update and verify rendered tab/screen/[RO] badge.
    app.apply_event(IpcEvent::WorkerSnapshot {
        run_id: "run-abcdef123456".into(),
        task_id: "task-1".into(),
        cols: 120,
        rows: 28,
        vt_replay: b"[session] sid-1\r\n".to_vec(),
    });
    app.apply_event(IpcEvent::WorkerOutput {
        run_id: "run-abcdef123456".into(),
        task_id: "task-1".into(),
        seq: 1,
        data: b"[done] checks ok\r\n".to_vec(),
    });
    let mut updated = run;
    updated.status = WorkerRunStatus::Succeeded;
    app.apply_event(IpcEvent::WorkerRunUpdated(updated));
    app.apply_event(IpcEvent::SchedulerNotice {
        project_id: "proj-1".into(),
        task_id: Some("task-1".into()),
        code: "notice".into(),
        message: "ok".into(),
    });

    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw worker run");

    let top = row_text(terminal.backend(), 0);
    let body = format!(
        "{}\n{}",
        row_text(terminal.backend(), 1),
        row_text(terminal.backend(), 2)
    );
    let footer = row_text(terminal.backend(), height - 1);
    assert!(top.contains("W:run-abcd"), "expected short worker id in top bar: {top}");
    assert!(top.contains("Succeeded"), "expected updated status in top bar: {top}");
    assert!(body.contains("[session] sid-1"), "expected session line: {body}");
    assert!(body.contains("[done] checks ok"), "expected worker output delta: {body}");
    assert!(footer.contains("[RO]"), "expected [RO] footer badge: {footer}");
}

#[test]
fn orchestration_tab_is_read_only_cycles_and_renders_live_audits_bus_and_worker_tail() {
    use swarmoo_core::{
        AuditLayer, LandingStatus, MilestoneExecutionMode, MilestoneRecord, MilestoneStatus,
        OrchestrationRunStatus, OrchestrationRunSummary, OrchestrationStrategy, SwarmBusKind,
        SwarmBusMessage,
    };

    let width = 120u16;
    let height = 18u16;
    let orch = OrchestrationRunSummary {
        id: "orch-abcdef123456".into(),
        project_id: "proj-1".into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: "Ship TUI orchestration panel".into(),
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        pause_reason: None,
        stop_reason: None,
        branch: Some("swarmoo/orch/orch-abcdef123456".into()),
        landing_status: Some(LandingStatus::KeepBranch {
            branch: Some("swarmoo/orch/orch-abcdef123456".into()),
        }),
        current_round: 1,
        current_generation: 2,
        milestones_completed: 1,
        milestones_total: 2,
        total_input_tokens: 100,
        total_output_tokens: 50,
        created_at: 1,
        updated_at: 2,
        finished_at: None,
    };
    let orch_worker = WorkerRunRecord {
        id: "wr-orch-99".into(),
        project_id: "proj-1".into(),
        task_id: "task-o1".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: None,
        effort: None,
        cli_session_id: None,
        worktree_path: "/tmp/wt".into(),
        branch: Some("swarmoo/orch/orch-abcdef123456".into()),
        bundle_hash: "c".repeat(64),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: None,
        error_summary: None,
        started_at: 1,
        finished_at: None,
        orchestration_run_id: Some("orch-abcdef123456".into()),
        milestone_id: Some("ms-2".into()),
        generation: Some(2),
    };
    let mut snapshot = make_snapshot(vec![make_bot("b1", "Admin", BotState::Idle)]);
    snapshot.active_runs = vec![orch_worker];
    snapshot.orchestrations = vec![orch.clone()];

    let mut app = TuiApp::new(width, height, Locale::En);
    let _ = app.apply_snapshot(&snapshot);

    // Alt+Right: Bot -> WorkerRun -> Orchestration
    let _ = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_run_id(), Some("wr-orch-99"));

    let reqs = app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Right,
        KeyModifiers::ALT,
    )));
    assert_eq!(app.active_bot_id(), None);
    assert_eq!(app.active_run_id(), None);
    assert_eq!(app.active_orchestration_id(), Some("orch-abcdef123456"));
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::OrchestrationGet { run_id } if run_id == "orch-abcdef123456"
    )));
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::SwarmBusRead { run_id, .. } if run_id == "orch-abcdef123456"
    )));

    // Strictly read-only: typing, Ctrl+C, Paste, and Resize are ignored.
    assert!(app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))).is_empty());
    assert!(app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))).is_empty());
    assert!(app.handle_event(Event::Paste("echo pwned".into())).is_empty());
    assert!(app.handle_event(Event::Resize(100, 30)).is_empty());
    assert!(!app.should_quit());

    // Live events populate status, milestones, generation, audits, Swarm Bus, and linked worker tail.
    let mut paused = orch;
    paused.status = OrchestrationRunStatus::Paused;
    paused.paused_from_status = Some(OrchestrationRunStatus::Auditing);
    app.apply_event(IpcEvent::OrchestrationUpdated(paused));
    app.apply_event(IpcEvent::OrchestrationGenerationRotated {
        run_id: "orch-abcdef123456".into(),
        generation: 3,
        reason: "token_ratio".into(),
        handoff_id: "hf-3".into(),
    });
    app.apply_event(IpcEvent::OrchestrationMilestoneUpdated {
        run_id: "orch-abcdef123456".into(),
        milestone: MilestoneRecord {
            run_id: "orch-abcdef123456".into(),
            id: "ms-1".into(),
            seq_order: 1,
            title: "Core wiring".into(),
            description: String::new(),
            deps: vec![],
            execution_mode: MilestoneExecutionMode::SingleWorker,
            scope: "repo-root".into(),
            write_allowlist: vec![],
            protected_paths: vec![],
            allow_test_modification: false,
            required_audit_layers: vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance],
            criteria: vec![],
            ratchet_ids: vec![],
            status: MilestoneStatus::Completed,
            audit_attempts: 1,
            audit_base_commit_sha: None,
            checkpoint_commit_sha: Some("abc1234567".into()),
            worktree_path: None,
            updated_at: 3,
        },
    });
    app.apply_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: "orch-abcdef123456".into(),
        milestone_scope: "ms-1".into(),
        layer: AuditLayer::DeterministicRatchet,
        attempt: 1,
        approved: true,
    });
    app.apply_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: "orch-abcdef123456".into(),
        milestone_scope: "ms-1".into(),
        layer: AuditLayer::SpecConformance,
        attempt: 1,
        approved: false,
    });
    app.apply_event(IpcEvent::SwarmBusMessageAdded(SwarmBusMessage {
        run_id: "orch-abcdef123456".into(),
        seq: 1,
        channel: "general".into(),
        sender_id: "worker-1".into(),
        kind: SwarmBusKind::Progress,
        content: "Running checks".into(),
        mentions: vec![],
        reply_to_seq: None,
        requires_ack: false,
        acked_by: vec![],
        created_at: 4,
    }));
    app.apply_event(IpcEvent::WorkerOutput {
        run_id: "wr-orch-99".into(),
        task_id: "task-o1".into(),
        seq: 1,
        data: b"tail-line-from-worker\r\n".to_vec(),
    });

    let backend = TestBackend::new(width, height);
    let mut terminal = RatatuiTerminal::new(backend).expect("test terminal");
    terminal.draw(|f| app.render(f)).expect("draw orch panel");

    let all_rows: String = (0..height)
        .map(|y| row_text(terminal.backend(), y))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(all_rows.contains("O:orch-abc"), "expected orchestration tab label: {all_rows}");
    assert!(all_rows.contains("Goal"), "expected Goal alias badge: {all_rows}");
    assert!(all_rows.contains("Paused"), "expected Paused status: {all_rows}");
    assert!(all_rows.contains("Gen #3"), "expected rotated Gen #3: {all_rows}");
    assert!(all_rows.contains("L1:OK"), "expected L1:OK audit badge: {all_rows}");
    assert!(all_rows.contains("L2:BLK"), "expected L2:BLK audit badge: {all_rows}");
    assert!(all_rows.contains("Running checks"), "expected Swarm Bus message: {all_rows}");
    assert!(all_rows.contains("tail-line-from-worker"), "expected linked worker output tail: {all_rows}");
    assert!(row_text(terminal.backend(), height - 1).contains("[RO]"));

    // Toggle to ZH and verify [只读] badge.
    let _ = app.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT)));
    terminal.draw(|f| app.render(f)).expect("draw zh orch panel");
    assert!(row_text(terminal.backend(), height - 1).contains("[只读]"));
}
