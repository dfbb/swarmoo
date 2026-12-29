use std::path::PathBuf;
use std::time::{Duration, Instant};

use swarmoo_core::{
    AssetLayer, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState, CapabilityKind,
    CapabilityPreviewResult, CapabilitySummary, ChatMessage, ConfigPatch, CustomLlmApiConfig,
    EnforcedRunPolicy, EngineKind, FindingAdjudication, InboxCategory, InboxItem, InboxScope,
    InboxStatus, IpcEvent, IpcFrame, IpcListener, IpcRequest, IpcResponse, JrpgTheme, Locale,
    ModelSlot, PowCommandResult, PowEvidence, Project, ProjectSpec, ResetCardHookConfig,
    ResolvedCapabilityBundle, ReviewFinding, ReviewSeverity, RiskLane, SafetyMode,
    SkillActivationMode, SkillScriptTrust, SleepytokenConfig, SleepytokenSourcesConfig,
    TaskExecutionMode, TaskSpec, TaskStatus, WorkerRunRecord, WorkerRunRole, WorkerRunStatus,
    WorkspaceSnapshot, read_frame, write_frame,
};
use swarmoo_gui::assets::{
    BOT_SPRITE_H, BOT_SPRITE_W, BUBBLE_H, BUBBLE_W, BubbleKind, EXPRESSION_ICON_H,
    EXPRESSION_ICON_W, HUMAN_SPRITE_H, HUMAN_SPRITE_W, JETBRAINS_MONO_BOLD,
    JETBRAINS_MONO_REGULAR, SpriteAtlas, THEME_BG_H, THEME_BG_W,
};
use swarmoo_gui::controller::{
    CapabilitiesSubTab, CloseAction, GuiController, NavTab, SettingsSubTab,
};
use swarmoo_gui::ipc_bridge::{BridgeMessage, IpcBridge};
use swarmoo_gui::jrpg::{BubbleMessage, MapHit, MapRect, build_map_layout, hit_test_map};
use swarmoo_gui::terminal::{DEFAULT_MAX_SCROLLBACK, TerminalCanvasState};
use swarmoo_vt::{KeyAction, KeyCode, KeyInput, Mods};

const ALL_THEMES: [JrpgTheme; 3] = [
    JrpgTheme::HeroesDemonLord,
    JrpgTheme::Office,
    JrpgTheme::Classroom,
];

const ALL_STATES: [BotState; 10] = [
    BotState::Idle,
    BotState::Thinking,
    BotState::Coding,
    BotState::Running,
    BotState::Communicating,
    BotState::Reviewing,
    BotState::WaitingHuman,
    BotState::Done,
    BotState::Error,
    BotState::Sleeping,
];

const ALL_BUBBLES: [BubbleKind; 4] = [
    BubbleKind::Chat,
    BubbleKind::Approval,
    BubbleKind::Blocker,
    BubbleKind::Deliverable,
];

#[test]
fn embedded_fonts_and_zlib_bgra8_atlas_decode_deterministically() {
    // TrueType magic bytes (0x00010000) confirm real embedded font payloads.
    assert!(JETBRAINS_MONO_REGULAR.len() > 100_000);
    assert!(JETBRAINS_MONO_BOLD.len() > 100_000);
    assert_eq!(&JETBRAINS_MONO_REGULAR[..4], &[0x00, 0x01, 0x00, 0x00]);
    assert_eq!(&JETBRAINS_MONO_BOLD[..4], &[0x00, 0x01, 0x00, 0x00]);

    // Atlas must decompress purely from embedded bytes even when CWD is '/'.
    let prev_cwd = std::env::current_dir().expect("cwd");
    std::env::set_current_dir("/").expect("chdir /");
    let atlas = SpriteAtlas::load_embedded().expect("decode embedded atlas");
    std::env::set_current_dir(prev_cwd).expect("restore cwd");

    assert_eq!(atlas.bgra8().len() % 4, 0);
    assert!(atlas.raw_compressed_len() > 0);
    assert!(atlas.raw_compressed_len() < atlas.bgra8().len());

    // Every theme backdrop has distinct pixels and exact BGRA8 byte length.
    let mut bg_slices = Vec::new();
    for theme in ALL_THEMES {
        let region = atlas.theme_backdrop(theme);
        assert_eq!((region.width, region.height), (THEME_BG_W, THEME_BG_H));
        let bytes = atlas.region_bgra(region);
        assert_eq!(bytes.len(), (THEME_BG_W * THEME_BG_H * 4) as usize);
        assert!(!bg_slices.contains(&bytes));
        bg_slices.push(bytes);
    }

    // Human Super-Bot has 2 distinct animation frames.
    let h0 = atlas.region_bgra(atlas.human_sprite(0));
    let h1 = atlas.region_bgra(atlas.human_sprite(1));
    assert_eq!(h0.len(), (HUMAN_SPRITE_W * HUMAN_SPRITE_H * 4) as usize);
    assert_ne!(h0, h1);

    // Every (theme, BotState) maps to a distinct sprite with 2 distinct animation frames.
    let mut seen_state_sprites: Vec<&[u8]> = Vec::new();
    for theme in ALL_THEMES {
        for state in ALL_STATES {
            let f0 = atlas.region_bgra(atlas.bot_sprite(theme, state, 0));
            let f1 = atlas.region_bgra(atlas.bot_sprite(theme, state, 1));
            assert_eq!(f0.len(), (BOT_SPRITE_W * BOT_SPRITE_H * 4) as usize);
            assert_ne!(f0, f1, "frames must differ for {theme:?}/{state:?}");
            assert!(
                !seen_state_sprites.contains(&f0),
                "duplicate sprite for {theme:?}/{state:?}"
            );
            seen_state_sprites.push(f0);
        }
    }

    // Every BotState has a distinct, non-empty Dragon Quest expression icon.
    let mut seen_expressions = Vec::new();
    for state in ALL_STATES {
        let e = atlas.region_bgra(atlas.expression_icon(state));
        assert_eq!(e.len(), (EXPRESSION_ICON_W * EXPRESSION_ICON_H * 4) as usize);
        assert!(e.iter().any(|&v| v != 0));
        assert!(!seen_expressions.contains(&e));
        seen_expressions.push(e);
    }

    // Every flying message bubble kind is distinct and non-empty.
    let mut seen_bubbles = Vec::new();
    for kind in ALL_BUBBLES {
        let b = atlas.region_bgra(atlas.bubble_sprite(kind));
        assert_eq!(b.len(), (BUBBLE_W * BUBBLE_H * 4) as usize);
        assert!(b.iter().any(|&v| v != 0));
        assert!(!seen_bubbles.contains(&b));
        seen_bubbles.push(b);
    }
}

fn sample_bot(id: &str, state: BotState, role: BotRole) -> Bot {
    Bot {
        id: id.into(),
        project_id: "proj-1".into(),
        nickname: id.into(),
        avatar_id: id.into(),
        engine: EngineKind::Codex,
        role,
        model_slot: ModelSlot::Coder,
        safety_mode: None,
        account_profile: None,
        mcp_enabled: false,
        state,
        worktree_path: None,
        bare_profile: true,
    }
}

#[test]
fn jrpg_map_binds_all_states_and_themes_and_hit_tests_bots_and_bubbles() {
    let atlas = SpriteAtlas::load_embedded().expect("atlas");
    let viewport = MapRect {
        x: 0.0,
        y: 0.0,
        w: 640.0,
        h: 384.0,
    };

    for theme in ALL_THEMES {
        let bots: Vec<Bot> = ALL_STATES
            .iter()
            .enumerate()
            .map(|(i, &st)| sample_bot(&format!("bot-{i}"), st, BotRole::Worker))
            .collect();
        let bubbles = vec![
            BubbleMessage {
                id: "inbox-42".into(),
                kind: BubbleKind::Approval,
                from_bot_id: Some("bot-6".into()),
                to_bot_id: None,
                label: "git push".into(),
            },
            BubbleMessage {
                id: "chat-99".into(),
                kind: BubbleKind::Chat,
                from_bot_id: Some("bot-4".into()),
                to_bot_id: Some("bot-0".into()),
                label: "@bot-0 hi".into(),
            },
        ];

        let layout_f0 = build_map_layout(theme, viewport, &bots, &bubbles, Some("bot-2"), 0);
        let layout_f1 = build_map_layout(theme, viewport, &bots, &bubbles, Some("bot-2"), 1);

        assert_eq!(layout_f0.bots.len(), 10);
        let mut regions = Vec::new();
        for (i, placed) in layout_f0.bots.iter().enumerate() {
            assert_eq!(placed.sprite, atlas.bot_sprite(theme, ALL_STATES[i], 0));
            assert_eq!(placed.expression, atlas.expression_icon(ALL_STATES[i]));
            assert_eq!(
                layout_f1.bots[i].sprite,
                atlas.bot_sprite(theme, ALL_STATES[i], 1)
            );
            assert!(!regions.contains(&placed.sprite));
            regions.push(placed.sprite);
            assert_eq!(placed.is_focused, placed.bot_id == "bot-2");

            // Clicking the center of every Bot focuses that Bot's PTY/details panel.
            let cx = placed.rect.x + placed.rect.w * 0.5;
            let cy = placed.rect.y + placed.rect.h * 0.5;
            assert_eq!(
                hit_test_map(&layout_f0, cx, cy),
                Some(MapHit::FocusBot(placed.bot_id.clone()))
            );
        }

        // Clicking a flying message bubble opens that exact Chat/Inbox item.
        for b in &layout_f0.bubbles {
            let bx = b.rect.x + b.rect.w * 0.5;
            let by = b.rect.y + b.rect.h * 0.5;
            assert_eq!(
                hit_test_map(&layout_f0, bx, by),
                Some(MapHit::OpenMessage {
                    chat_or_inbox_id: b.id.clone()
                })
            );
        }

        // Clicking empty top-left corner returns None.
        assert_eq!(hit_test_map(&layout_f0, 1.0, 1.0), None);

        // Active bots animate position across ticks while stopped bots stay still.
        let layout_f5 = build_map_layout(theme, viewport, &bots, &bubbles, Some("bot-2"), 5);
        assert_ne!(layout_f0.bots[2].rect.x, layout_f5.bots[2].rect.x);
        assert_eq!(layout_f0.bots[7].rect.x, layout_f5.bots[7].rect.x);
    }
}

fn frame_row_text(frame: &swarmoo_vt::RenderFrame, row_idx: usize) -> String {
    frame.rows_data[row_idx]
        .cells
        .iter()
        .filter(|c| c.cell_span > 0)
        .map(|c| {
            if c.grapheme.is_empty() {
                ' '.to_string()
            } else {
                c.grapheme.iter().collect::<String>()
            }
        })
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[test]
fn terminal_canvas_handles_ipc_stream_selection_ime_ctrl_c_and_10k_scrollback_under_50ms() {
    let mut canvas = TerminalCanvasState::new(80, 24, DEFAULT_MAX_SCROLLBACK);
    assert!(DEFAULT_MAX_SCROLLBACK >= 10_000);

    // Snapshot seeds terminal replay, output appends live bytes.
    canvas.apply_event(&IpcEvent::PtySnapshot {
        bot_id: "bot-1".into(),
        cols: 80,
        rows: 24,
        vt_replay: b"Hello \x1b[1;32mSwarmoo\x1b[0m\r\n".to_vec(),
    });
    canvas.apply_event(&IpcEvent::PtyOutput {
        bot_id: "bot-1".into(),
        seq: 1,
        data: b"second line".to_vec(),
    });

    let frame = canvas.render_frame();
    assert_eq!(frame.cols, 80);
    assert_eq!(frame.rows, 24);
    assert_eq!(frame_row_text(&frame, 0), "Hello Swarmoo");
    assert_eq!(frame_row_text(&frame, 1), "second line");

    // Selection extracts selected text from the local Terminal replica.
    canvas.begin_selection(6, 0);
    canvas.update_selection(12, 0);
    assert_eq!(canvas.selected_text().as_deref(), Some("Swarmoo"));
    canvas.clear_selection();
    assert_eq!(canvas.selected_text(), None);

    // IME preedit preview updates inline state and commit emits UTF-8 bytes.
    canvas.set_ime_preedit("nihao");
    assert_eq!(canvas.ime_preedit(), Some("nihao"));
    assert_eq!(canvas.commit_ime("你好"), "你好".as_bytes());
    assert_eq!(canvas.ime_preedit(), None);

    // Direct Ctrl+C encodes 0x03 immediately for hard interrupt.
    assert_eq!(canvas.encode_ctrl_c(), vec![0x03]);
    let encoded_ctrl_c = canvas.encode_key(&KeyInput {
        action: KeyAction::Press,
        key: KeyCode::Char('c'),
        mods: Mods(Mods::CTRL),
        utf8: String::new(),
    });
    assert_eq!(encoded_ctrl_c, vec![0x03]);

    // Bracketed paste wraps pasted text when requested by terminal mode.
    canvas.apply_event(&IpcEvent::PtyOutput {
        bot_id: "bot-1".into(),
        seq: 2,
        data: b"\x1b[?2004h".to_vec(),
    });
    assert_eq!(
        canvas.encode_paste("ls -la"),
        b"\x1b[200~ls -la\x1b[201~".to_vec()
    );

    // 10,500-line virtualized scrollback renders top/mid/bottom viewports in <50ms.
    let mut bulk = Vec::with_capacity(10_500 * 24);
    for i in 0..10_500 {
        bulk.extend_from_slice(format!("scrollback-line-{i:05}\r\n").as_bytes());
    }
    canvas.apply_event(&IpcEvent::PtySnapshot {
        bot_id: "bot-1".into(),
        cols: 80,
        rows: 24,
        vt_replay: bulk,
    });
    assert!(canvas.scrollback_len() >= 10_000);

    let max_offset = canvas.scrollback_len();
    for offset in [0, max_offset / 2, max_offset] {
        canvas.set_scroll_offset(offset);
        let t0 = Instant::now();
        let sliced = canvas.render_frame();
        let elapsed = t0.elapsed();
        assert_eq!(sliced.rows_data.len(), 24);
        assert!(
            elapsed.as_millis() < 50,
            "viewport render at offset {offset} took {elapsed:?}"
        );
    }

    canvas.set_scroll_offset(0);
    let bottom = canvas.render_frame();
    assert_eq!(frame_row_text(&bottom, 22), "scrollback-line-10499");
}

#[test]
fn controller_dispatches_locked_ipc_requests_and_enforces_inbox_kanban_and_close_policy() {
    let mut ctrl = GuiController::new();
    assert!(ctrl.keep_daemon_resident_on_close);
    assert_eq!(ctrl.locale, Locale::En);

    // Seed workspace snapshot with mixed Inbox categories and Kanban tasks.
    let mut snap = WorkspaceSnapshot::default();
    snap.projects.push(Project {
        id: "proj-1".into(),
        name: "Swarmoo".into(),
        primary_repo_path: PathBuf::from("/repo"),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::HeroesDemonLord,
        template_source: None,
        config_json: serde_json::json!({}),
    });
    snap.bots.push(sample_bot("bot-admin", BotState::Idle, BotRole::Admin));
    snap.user_inbox = [
        ("i-dec", InboxCategory::Decision),
        ("i-app", InboxCategory::Approval),
        ("i-blk", InboxCategory::Blocker),
        ("i-del", InboxCategory::Deliverable),
        ("i-req", InboxCategory::Request),
        ("i-err", InboxCategory::Error),
        ("i-wak", InboxCategory::Wake),
    ]
    .into_iter()
    .map(|(id, category)| InboxItem {
        id: id.into(),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some("proj-1".into()),
        category,
        status: InboxStatus::Pending,
        payload_json: "{}".into(),
        pow_evidence_json: None,
        priority: 100,
        created_at: 1,
    })
    .collect();
    snap.tasks = vec![
        BlackboardTask {
            id: "t-1".into(),
            project_id: "proj-1".into(),
            swarm_id: Some("sw-1".into()),
            title: "Build canvas".into(),
            description: String::new(),
            deps: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scope: "gui".into(),
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: None,
            race_engines: vec![],
            active_run_ids: vec![],
            winner_run_id: None,
            resolved_bundle_hash: None,
            assignee_bot_id: Some("bot-admin".into()),
            branch: Some("feat/canvas".into()),
            status: TaskStatus::InProgress,
            pow_status: None,
            pow_evidence_json: None,
            review_rounds: 0,
            ratchet_attempts: 0,
            review_reports: vec![],
            orchestration_run_id: None,
            milestone_id: None,
            local_task_id: None,
            criteria: vec![],
        },
        BlackboardTask {
            id: "t-2".into(),
            project_id: "proj-1".into(),
            swarm_id: None,
            title: "Review PR".into(),
            description: String::new(),
            deps: vec!["t-1".into()],
            lane: RiskLane::Full,
            execution_mode: TaskExecutionMode::Single,
            scope: "core".into(),
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: Some("spec/pr".into()),
            race_engines: vec![],
            active_run_ids: vec![],
            winner_run_id: None,
            resolved_bundle_hash: None,
            assignee_bot_id: None,
            branch: None,
            status: TaskStatus::ReadyForReview,
            pow_status: Some("verified".into()),
            pow_evidence_json: Some("{}".into()),
            review_rounds: 1,
            ratchet_attempts: 0,
            review_reports: vec![],
            orchestration_run_id: None,
            milestone_id: None,
            local_task_id: None,
            criteria: vec![],
        },
    ];
    ctrl.apply_snapshot(snap);

    // Attention-First Global User Inbox surfaces ONLY the 4 high-signal categories.
    let visible_ids: Vec<&str> = ctrl
        .visible_user_inbox()
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(visible_ids, vec!["i-dec", "i-app", "i-blk", "i-del"]);
    assert_eq!(ctrl.folded_inbox_count(), 3);

    // Kanban columns group Blackboard tasks by TaskStatus.
    let columns = ctrl.kanban_columns();
    assert_eq!(columns.in_progress.len(), 1);
    assert_eq!(columns.in_progress[0].id, "t-1");
    assert_eq!(columns.ready_for_review.len(), 1);
    assert_eq!(columns.ready_for_review[0].id, "t-2");

    // Project / Template actions emit exact locked variants; Capabilities/Quota/Remote live inside Settings.
    let proj_spec = ProjectSpec {
        id: Some("proj-2".into()),
        name: "Demo".into(),
        primary_repo_path: PathBuf::from("/tmp/demo"),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        template_source: None,
        config_json: None,
        spawn_admin: false,
    };
    ctrl.upsert_project(proj_spec.clone());
    ctrl.on_tab_selected(NavTab::Settings);
    ctrl.on_settings_subtab(SettingsSubTab::Capabilities);
    assert_eq!(ctrl.settings_subtab, SettingsSubTab::Capabilities);
    ctrl.export_template("proj-1", PathBuf::from("/tmp/tpl.zip"));
    ctrl.import_template(PathBuf::from("/tmp/tpl.zip"), PathBuf::from("/tmp/repo2"));

    // Bot spawn (default localized nickname) and teardown.
    let bot_spec = BotSpawnSpec {
        id: None,
        project_id: "proj-1".into(),
        nickname: None,
        avatar_id: None,
        engine: EngineKind::Codex,
        role: BotRole::Worker,
        model_slot: ModelSlot::Coder,
        safety_mode: None,
        account_profile: None,
        mcp_enabled: false,
        bare_profile: true,
        worktree_slug: Some("task-1".into()),
        branch: Some("feat/task-1".into()),
    };
    ctrl.spawn_bot(bot_spec);
    ctrl.teardown_bot("bot-admin");

    // Chat channel switch (main vs swarm:<task_id>) and @Bot post.
    ctrl.select_chat_channel("swarm:t-1");
    ctrl.post_chat("proj-1", "@bot-admin please verify");

    // Inbox Approve / Reject / Resolve actions.
    ctrl.resolve_inbox("i-app", true, Some("looks safe".into()));
    ctrl.resolve_inbox("i-blk", false, None);

    // Blackboard task upsert, PoW submit, CAS update, and warm search.
    let task_spec = TaskSpec {
        id: None,
        project_id: "proj-1".into(),
        swarm_id: Some("sw-1".into()),
        title: "Add tests".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: None,
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        assignee_bot_id: None,
        actor_id: None,
        branch: None,
        status: Some(TaskStatus::Pending),
    };
    ctrl.upsert_task(task_spec.clone());
    let pow = PowEvidence {
        commands: vec![PowCommandResult {
            command: "cargo test".into(),
            exit_code: 0,
            summary: "ok".into(),
        }],
        diff_stat: "1 file changed".into(),
        notes: None,
        ratchets: vec![],
    };
    ctrl.submit_task_pow("t-1", pow.clone());
    ctrl.bb_get("project:proj-1", "spec");
    ctrl.bb_cas_set("project:proj-1", "spec", 2, r#"{"v":3}"#, "human");
    ctrl.bb_search("proj-1", "scrollback", Some("warm"), 10);

    // Unified Capability Library CRUD + rollback + import + script trust.
    ctrl.on_capabilities_subtab(CapabilitiesSubTab::Prompts);
    ctrl.save_capability(
        CapabilityKind::Prompt,
        "worker",
        AssetLayer::Global,
        "---\nrole: worker\n---\n# Goal",
        Some("edit".into()),
    );
    ctrl.rollback_capability(CapabilityKind::Prompt, "worker", AssetLayer::Global, 1);
    ctrl.import_skill_dir(PathBuf::from("/tmp/orca-flow"), AssetLayer::Global);
    ctrl.set_skill_script_trust("orca-flow", AssetLayer::Global, true);

    // Quota / Sleepytoken / ConfigUpdate (4-slot, reset hook, optional API).
    ctrl.probe_quota_now();
    ctrl.tick_sleepytoken("proj-1");
    let patch = ConfigPatch {
        sleepytoken: Some(SleepytokenConfig {
            enabled: true,
            max_reset_window_secs: 3600,
            min_remaining_pct: 25.0,
            tier1_only: true,
            sources: SleepytokenSourcesConfig {
                swarmoo_sessions: true,
                markdown_dirs: vec![],
                repo_docs: true,
                gh_issues: false,
            },
        }),
        custom_llm_api: Some(Some(CustomLlmApiConfig {
            base_url: "https://example.invalid/v1".into(),
            model: "mini".into(),
            api_key_env: Some("MY_KEY".into()),
        })),
        reset_card_hooks: Some(vec![ResetCardHookConfig {
            engine: EngineKind::Codex,
            account_profile: None,
            command: "echo".into(),
            args: vec!["reset".into()],
            trigger_remaining_pct: 10.0,
            trigger_window: "5h".into(),
            cooldown_secs: 300,
        }]),
        ..ConfigPatch::default()
    };
    ctrl.update_config(patch.clone());

    // Remote Access toggle and EN/ZH i18n toggle.
    ctrl.toggle_remote(true, Some("secret-pw".into()));
    ctrl.toggle_locale();
    assert_eq!(ctrl.locale, Locale::Zh);

    // Map click routing: Bot focuses PTY/Bots tab; Inbox bubble opens Inbox; Chat bubble opens Chat.
    ctrl.apply_map_hit(MapHit::FocusBot("bot-admin".into()));
    assert_eq!(ctrl.selected_bot_id.as_deref(), Some("bot-admin"));
    ctrl.apply_map_hit(MapHit::OpenMessage {
        chat_or_inbox_id: "i-app".into(),
    });
    assert_eq!(ctrl.active_tab, NavTab::Inbox);
    ctrl.push_chat_message(ChatMessage {
        id: "chat-7".into(),
        project_id: "proj-1".into(),
        channel_id: "main".into(),
        sender_bot_id: "bot-admin".into(),
        priority: 50,
        content: "hi".into(),
        created_at: 2,
    });
    ctrl.apply_map_hit(MapHit::OpenMessage {
        chat_or_inbox_id: "chat-7".into(),
    });
    assert_eq!(ctrl.active_tab, NavTab::Chat);

    // Verify default close leaves Daemon resident without sending DaemonStop.
    let close_action = ctrl.handle_close_request();
    assert_eq!(close_action, CloseAction::CloseKeepDaemon);

    let sent = ctrl.drain_requests();
    assert!(!sent.iter().any(|r| matches!(r, IpcRequest::DaemonStop)));
    assert!(sent.contains(&IpcRequest::ProjectUpsert(proj_spec)));
    assert!(sent.contains(&IpcRequest::TemplateExport {
        project_id: "proj-1".into(),
        dest: PathBuf::from("/tmp/tpl.zip"),
    }));
    assert!(sent.contains(&IpcRequest::TemplateImport {
        src: PathBuf::from("/tmp/tpl.zip"),
        repo_path: PathBuf::from("/tmp/repo2"),
    }));
    assert!(sent.iter().any(|r| matches!(
        r,
        IpcRequest::BotSpawn(spec) if spec.nickname.as_deref() == Some("Alice")
    )));
    assert_eq!(ctrl.default_nickname(), "小美");
    assert!(sent.contains(&IpcRequest::BotTeardown {
        bot_id: "bot-admin".into(),
    }));
    assert!(sent.contains(&IpcRequest::ChatPost {
        project_id: "proj-1".into(),
        channel_id: "swarm:t-1".into(),
        sender_id: "human".into(),
        content: "@bot-admin please verify".into(),
    }));
    assert!(sent.contains(&IpcRequest::InboxResolve {
        item_id: "i-app".into(),
        approved: true,
        note: Some("looks safe".into()),
    }));
    assert!(sent.contains(&IpcRequest::InboxResolve {
        item_id: "i-blk".into(),
        approved: false,
        note: None,
    }));
    assert!(sent.contains(&IpcRequest::TaskUpsert(task_spec)));
    assert!(sent.contains(&IpcRequest::TaskSubmitPow {
        task_id: "t-1".into(),
        pow,
    }));
    assert!(sent.contains(&IpcRequest::BbGet {
        namespace: "project:proj-1".into(),
        key: "spec".into(),
    }));
    assert!(sent.contains(&IpcRequest::BbCasSet {
        namespace: "project:proj-1".into(),
        key: "spec".into(),
        expected_version: 2,
        value_json: r#"{"v":3}"#.into(),
        updated_by: "human".into(),
    }));
    assert!(sent.contains(&IpcRequest::BbSearch {
        project_id: "proj-1".into(),
        query: "scrollback".into(),
        tier: Some("warm".into()),
        limit: 10,
    }));
    assert!(sent.contains(&IpcRequest::CapabilitySave {
        kind: CapabilityKind::Prompt,
        id: "worker".into(),
        layer: AssetLayer::Global,
        project_id: None,
        content: "---\nrole: worker\n---\n# Goal".into(),
        note: Some("edit".into()),
    }));
    assert!(sent.contains(&IpcRequest::CapabilityRollback {
        kind: CapabilityKind::Prompt,
        id: "worker".into(),
        layer: AssetLayer::Global,
        project_id: None,
        target_version: 1,
    }));
    assert!(sent.contains(&IpcRequest::SkillImportDir {
        src_dir: PathBuf::from("/tmp/orca-flow"),
        layer: AssetLayer::Global,
        project_id: None,
    }));
    assert!(sent.contains(&IpcRequest::SkillSetScriptTrust {
        skill_id: "orca-flow".into(),
        layer: AssetLayer::Global,
        project_id: None,
        trusted: true,
    }));
    assert!(sent.contains(&IpcRequest::QuotaProbeNow));
    assert!(sent.contains(&IpcRequest::SleepytokenTick {
        project_id: "proj-1".into(),
    }));
    assert!(sent.contains(&IpcRequest::ConfigUpdate(patch)));
    assert!(sent.contains(&IpcRequest::RemoteToggle {
        enabled: true,
        password: Some("secret-pw".into()),
    }));
    assert!(sent.contains(&IpcRequest::ConfigUpdate(ConfigPatch {
        locale: Some(Locale::Zh),
        ..ConfigPatch::default()
    })));

    // Explicit Stop Daemon action sends DaemonStop.
    assert_eq!(ctrl.stop_daemon_and_quit(), CloseAction::StopDaemonAndExit);
    assert_eq!(ctrl.drain_requests(), vec![IpcRequest::DaemonStop]);
}

#[test]
fn terminal_selection_works_with_nonempty_scrollback_and_scrolled_offset() {
    let mut canvas = TerminalCanvasState::new(80, 10, DEFAULT_MAX_SCROLLBACK);
    let mut replay = Vec::new();
    for i in 0..40 {
        replay.extend_from_slice(format!("line-{i:02}-ALPHA\r\n").as_bytes());
    }
    canvas.apply_event(&IpcEvent::PtySnapshot {
        bot_id: "bot-1".into(),
        cols: 80,
        rows: 10,
        vt_replay: replay,
    });
    assert!(canvas.scrollback_len() > 0);

    // At bottom viewport (scroll_offset = 0), viewport row 0 contains line-31-ALPHA.
    let frame = canvas.render_frame();
    let row0 = frame_row_text(&frame, 0);
    assert!(row0.ends_with("ALPHA"), "unexpected row0: {row0}");
    let alpha_start = row0.find("ALPHA").expect("ALPHA start") as u16;
    canvas.begin_selection(alpha_start, 0);
    canvas.update_selection(alpha_start + 4, 0);
    assert_eq!(canvas.selected_text().as_deref(), Some("ALPHA"));

    // Scrolled back into history (scroll_offset = 10), selection still maps viewport row once.
    canvas.set_scroll_offset(10);
    let scrolled_frame = canvas.render_frame();
    let srow2 = frame_row_text(&scrolled_frame, 2);
    assert!(srow2.starts_with("line-"), "unexpected srow2: {srow2}");
    canvas.begin_selection(0, 2);
    canvas.update_selection(6, 2);
    assert_eq!(canvas.selected_text().as_deref(), Some(&srow2[..7]));
}

#[test]
fn controller_enqueues_pty_attach_on_initial_selection_and_map_focus() {
    let mut ctrl = GuiController::new();
    let mut snap = WorkspaceSnapshot::default();
    snap.bots.push(sample_bot("bot-a", BotState::Idle, BotRole::Admin));
    snap.bots.push(sample_bot("bot-b", BotState::Coding, BotRole::Worker));
    ctrl.apply_snapshot(snap);

    let initial = ctrl.drain_requests();
    assert!(
        initial.iter().any(|r| matches!(
            r,
            IpcRequest::PtyAttach { bot_id, .. } if bot_id == "bot-a"
        )),
        "expected PtyAttach for initial bot-a, got {initial:?}"
    );

    ctrl.apply_map_hit(MapHit::FocusBot("bot-b".into()));
    let focused = ctrl.drain_requests();
    assert!(
        focused.iter().any(|r| matches!(
            r,
            IpcRequest::PtyAttach { bot_id, .. } if bot_id == "bot-b"
        )),
        "expected PtyAttach for focused bot-b, got {focused:?}"
    );
}

#[test]
fn ipc_bridge_multiplexes_rpcs_and_live_events_before_and_after_pty_attach() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock = tmp.path().join("daemon.sock");
    let sock_srv = sock.clone();

    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let listener = IpcListener::bind(&sock_srv).await.expect("bind");
            let mut tasks = Vec::new();
            for _ in 0..2 {
                let Ok(Ok(mut stream)) =
                    tokio::time::timeout(Duration::from_secs(3), listener.accept()).await
                else {
                    break;
                };
                let stop_tx = stop_tx.clone();
                tasks.push(tokio::spawn(async move {
                    while let Ok(Some(IpcFrame::Request { id, req, .. })) =
                        read_frame::<_, IpcFrame>(&mut stream).await
                    {
                        match req {
                            IpcRequest::SubscribeEvents => {
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Response {
                                        id,
                                        resp: IpcResponse::ack("subscribed"),
                                    },
                                )
                                .await;
                                // Emit a live InboxUpdated event BEFORE any PtyAttach!
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Event(IpcEvent::InboxUpdated {
                                        item_id: "urgent-1".into(),
                                        scope: "user".into(),
                                    }),
                                )
                                .await;
                            }
                            IpcRequest::PtyAttach { bot_id, cols, rows } => {
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Response {
                                        id,
                                        resp: IpcResponse::ack(format!("attached:{bot_id}")),
                                    },
                                )
                                .await;
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Event(IpcEvent::PtySnapshot {
                                        bot_id: bot_id.clone(),
                                        cols,
                                        rows,
                                        vt_replay: b"snap-ok".to_vec(),
                                    }),
                                )
                                .await;
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Event(IpcEvent::PtyOutput {
                                        bot_id,
                                        seq: 1,
                                        data: b"-live".to_vec(),
                                    }),
                                )
                                .await;
                            }
                            IpcRequest::Ping => {
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Response {
                                        id,
                                        resp: IpcResponse::ack("pong"),
                                    },
                                )
                                .await;
                            }
                            IpcRequest::DaemonStop => {
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Response {
                                        id,
                                        resp: IpcResponse::ack("stopping"),
                                    },
                                )
                                .await;
                                let _ = stop_tx.send(());
                                break;
                            }
                            _ => {
                                let _ = write_frame(
                                    &mut stream,
                                    &IpcFrame::Response {
                                        id,
                                        resp: IpcResponse::ack("ok"),
                                    },
                                )
                                .await;
                            }
                        }
                    }
                }));
            }
            for t in tasks {
                let _ = t.await;
            }
        });
    });

    // Wait briefly for socket bind.
    let bind_deadline = Instant::now() + Duration::from_secs(2);
    while !sock.exists() && Instant::now() < bind_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    let bridge = IpcBridge::connect_socket(sock);
    bridge.send(IpcRequest::Ping);
    bridge.send(IpcRequest::PtyAttach {
        bot_id: "bot-1".into(),
        cols: 80,
        rows: 24,
    });

    let mut saw_pre_attach_inbox = false;
    let mut saw_ping = false;
    let mut saw_attach_resp = false;
    let mut saw_snapshot = false;
    let mut saw_output = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !(saw_pre_attach_inbox && saw_ping && saw_attach_resp && saw_snapshot && saw_output)
        && Instant::now() < deadline
    {
        for msg in bridge.drain_messages() {
            match msg {
                BridgeMessage::Response {
                    request: IpcRequest::Ping,
                    response: IpcResponse::Ack { .. },
                } => saw_ping = true,
                BridgeMessage::Response {
                    request: IpcRequest::PtyAttach { .. },
                    response: IpcResponse::Ack { .. },
                } => saw_attach_resp = true,
                BridgeMessage::Event(IpcEvent::InboxUpdated { item_id, .. })
                    if item_id == "urgent-1" =>
                {
                    saw_pre_attach_inbox = true;
                }
                BridgeMessage::Event(IpcEvent::PtySnapshot { vt_replay, .. }) => {
                    assert_eq!(vt_replay, b"snap-ok");
                    saw_snapshot = true;
                }
                BridgeMessage::Event(IpcEvent::PtyOutput { data, .. }) => {
                    assert_eq!(data, b"-live");
                    saw_output = true;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        saw_pre_attach_inbox,
        "GUI must receive live InboxUpdated before any PtyAttach"
    );
    assert!(saw_ping, "missing Ping RPC response");
    assert!(saw_attach_resp, "missing PtyAttach IpcFrame::Response");
    assert!(saw_snapshot, "missing PtySnapshot IpcFrame::Event");
    assert!(saw_output, "missing PtyOutput IpcFrame::Event");

    assert!(bridge.stop_daemon_sync().is_ok());
    stop_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("server must receive synchronous DaemonStop");
    drop(bridge);
    server.join().expect("server thread");
}

#[test]
fn headless_gui_controller_handles_typed_responses_drafts_cascades_and_terminal_events() {
    let mut ctrl = GuiController::new();

    // BbGet populates last_bb_entry and FormDrafts without needing eframe.
    ctrl.apply_response(
        IpcRequest::BbGet {
            namespace: "project:p1".into(),
            key: "spec".into(),
        },
        IpcResponse::BlackboardEntry(Some(swarmoo_core::BlackboardEntry {
            namespace: "project:p1".into(),
            key: "spec".into(),
            version: 4,
            value_json: r#"{"ok":true}"#.into(),
            updated_by: "human".into(),
            updated_at: 10,
        })),
    );
    assert_eq!(ctrl.drafts.bb_version, "4");
    assert_eq!(ctrl.drafts.bb_value, r#"{"ok":true}"#);
    assert!(ctrl.last_bb_entry.is_some());

    // CasConflict surfaces banner directly in headless controller.
    ctrl.apply_response(
        IpcRequest::BbCasSet {
            namespace: "project:p1".into(),
            key: "spec".into(),
            expected_version: 3,
            value_json: "{}".into(),
            updated_by: "human".into(),
        },
        IpcResponse::CasConflict {
            current_version: 4,
            current_value_json: r#"{"ok":true}"#.into(),
        },
    );
    assert!(
        ctrl.status_banner
            .as_deref()
            .unwrap_or("")
            .contains("CAS conflict (version=4)")
    );

    // InboxUpdated triggers GetSnapshot refresh cascade; PtySnapshot updates shared ClientTerminal replica.
    let _ = ctrl.drain_requests();
    ctrl.apply_event(IpcEvent::InboxUpdated {
        item_id: "i1".into(),
        scope: "user".into(),
    });
    assert!(ctrl.drain_requests().contains(&IpcRequest::GetSnapshot));

    ctrl.apply_event(IpcEvent::PtySnapshot {
        bot_id: "b1".into(),
        cols: 80,
        rows: 24,
        vt_replay: b"headless-term".to_vec(),
    });
    assert!(ctrl.terminals.contains_key("b1"));

    // BotStateChanged for an unknown bot (0-Bot startup or Hot Handoff replacement) refreshes snapshot.
    let _ = ctrl.drain_requests();
    ctrl.apply_event(IpcEvent::BotStateChanged {
        bot_id: "handoff-bot-2".into(),
        state: BotState::Running,
    });
    assert!(ctrl.drain_requests().contains(&IpcRequest::GetSnapshot));

    // BackupResult updates status banner cleanly.
    ctrl.apply_response(
        IpcRequest::Ping,
        IpcResponse::BackupResult {
            backup: "backup-123.zip".into(),
        },
    );
    assert!(
        ctrl.status_banner
            .as_deref()
            .unwrap_or("")
            .contains("backup-123.zip")
    );
}

#[test]
fn capabilities_preview_worker_terminal_and_finding_adjudication_flow() {
    let mut ctrl = GuiController::new();
    ctrl.selected_project_id = Some("proj-1".into());
    ctrl.on_tab_selected(NavTab::Settings);
    ctrl.on_settings_subtab(SettingsSubTab::Capabilities);
    let _ = ctrl.drain_requests();

    ctrl.apply_response(
        IpcRequest::CapabilityList {
            kind: Some(CapabilityKind::Skill),
            project_id: Some("proj-1".into()),
            query: None,
        },
        IpcResponse::Capabilities(vec![
            CapabilitySummary {
                kind: CapabilityKind::Skill,
                id: "check-changed".into(),
                layer: AssetLayer::Builtin,
                version: 1,
                display_name: "check-changed".into(),
                description: "Scoped verification".into(),
                default_mode: Some(SkillActivationMode::OnDemand),
                default_lane: None,
                script_trust: Some(SkillScriptTrust::Untrusted),
                has_scripts: false,
                hit_count: 3,
                last_used_at: None,
            },
            CapabilitySummary {
                kind: CapabilityKind::Skill,
                id: "orca-flow".into(),
                layer: AssetLayer::Global,
                version: 2,
                display_name: "orca-flow".into(),
                description: "Multi-model flow".into(),
                default_mode: Some(SkillActivationMode::OnDemand),
                default_lane: None,
                script_trust: Some(SkillScriptTrust::Untrusted),
                has_scripts: true,
                hit_count: 0,
                last_used_at: None,
            },
        ]),
    );
    ctrl.drafts.cap_query = "scoped".into();
    let filtered = ctrl.filtered_capabilities();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "check-changed");

    // Effective Context Preview response opens preview modal and populates bundle.
    ctrl.preview_capabilities("proj-1", BotRole::Worker, None, None);
    let reqs = ctrl.drain_requests();
    assert!(matches!(
        reqs.as_slice(),
        [IpcRequest::CapabilityPreview { project_id, role: BotRole::Worker, .. }]
            if project_id == "proj-1"
    ));
    ctrl.apply_response(
        IpcRequest::CapabilityPreview {
            project_id: "proj-1".into(),
            role: BotRole::Worker,
            bot_id: None,
            task_spec: None,
        },
        IpcResponse::CapabilityPreview(CapabilityPreviewResult {
            bundle: ResolvedCapabilityBundle {
                bundle_hash: "a".repeat(64),
                prompt_id: "worker".into(),
                prompt_version: 1,
                prompt_layer: AssetLayer::Builtin,
                prompt_body: "Lean worker".into(),
                always_skills: vec![],
                on_demand_skills: vec![],
                effective_lane: RiskLane::Standard,
                ratchets: vec![],
                policy: EnforcedRunPolicy {
                    model_slot: ModelSlot::Coder,
                    read_only: false,
                    allowed_swarmoo_tools: vec!["skill_list".into(), "skill_read".into()],
                },
            },
            hot_context_md: "## Role Prompt\nLean worker".into(),
            estimated_tokens: 42,
            budget_tokens: 2_500,
        }),
    );
    assert!(ctrl.show_preview_modal);
    assert_eq!(ctrl.capability_preview.as_ref().unwrap().budget_tokens, 2_500);

    // Worker terminal ingestion + run status update.
    ctrl.attach_worker_terminal("run-1", 100, 24);
    ctrl.apply_event(IpcEvent::WorkerSnapshot {
        run_id: "run-1".into(),
        task_id: "t-1".into(),
        cols: 100,
        rows: 24,
        vt_replay: b"[session] sid-1\r\n".to_vec(),
    });
    ctrl.apply_event(IpcEvent::WorkerOutput {
        run_id: "run-1".into(),
        task_id: "t-1".into(),
        seq: 1,
        data: b"[done] ok\r\n".to_vec(),
    });
    ctrl.apply_event(IpcEvent::WorkerRunUpdated(WorkerRunRecord {
        id: "run-1".into(),
        project_id: "proj-1".into(),
        task_id: "t-1".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::ClaudeCode,
        model: None,
        effort: None,
        cli_session_id: Some("sid-1".into()),
        worktree_path: PathBuf::from("/tmp/wt"),
        branch: None,
        bundle_hash: "a".repeat(64),
        read_only: false,
        status: WorkerRunStatus::Succeeded,
        exit_code: Some(0),
        input_tokens: 1,
        output_tokens: 2,
        fallback_warning: None,
        error_summary: None,
        started_at: 1,
        finished_at: Some(2),
        orchestration_run_id: None,
        milestone_id: None,
        generation: None,
    }));
    assert!(ctrl.worker_terminals.contains_key("run-1"));
    assert_eq!(ctrl.snapshot.active_runs.len(), 1);

    // Structured review + finding Accept/Drop adjudication dispatch.
    let _ = ctrl.drain_requests();
    ctrl.submit_review(
        "t-1",
        None,
        "1 blocker",
        vec![ReviewFinding {
            severity: ReviewSeverity::Blocker,
            file: Some("src/lib.rs".into()),
            line: Some(12),
            rationale: "unchecked index".into(),
            adjudication: None,
            adjudication_note: None,
        }],
    );
    ctrl.adjudicate_finding("t-1", 1, 0, FindingAdjudication::Drop, Some("false positive".into()));
    let reqs = ctrl.drain_requests();
    assert!(matches!(&reqs[0], IpcRequest::TaskReviewSubmit { task_id, .. } if task_id == "t-1"));
    assert!(matches!(
        &reqs[1],
        IpcRequest::TaskAdjudicateFinding {
            task_id,
            round: 1,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            ..
        } if task_id == "t-1"
    ));

    // Lane filter partitions kanban_columns cleanly.
    ctrl.snapshot.tasks = vec![BlackboardTask {
        id: "fast-1".into(),
        project_id: "proj-1".into(),
        swarm_id: None,
        title: "Fast".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Fast,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::Pending,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    }];
    ctrl.kanban_lane_filter = Some(RiskLane::Full);
    assert!(ctrl.kanban_columns().pending.is_empty());
    ctrl.kanban_lane_filter = Some(RiskLane::Fast);
    assert_eq!(ctrl.kanban_columns().pending.len(), 1);
}

#[test]
fn quick_spawn_bot_inherits_project_safety_mode_and_enables_mcp() {
    let mut ctrl = GuiController::new();
    assert!(ctrl.drafts.bot_mcp);
    let _ = ctrl.drain_requests();
    ctrl.quick_spawn_bot("proj-yolo", EngineKind::Codex, BotRole::Worker, ModelSlot::Coder);
    let reqs = ctrl.drain_requests();
    let spawn = reqs
        .into_iter()
        .find_map(|r| match r {
            IpcRequest::BotSpawn(spec) => Some(spec),
            _ => None,
        })
        .expect("expected BotSpawn request");
    assert_eq!(spawn.safety_mode, None);
    assert!(spawn.mcp_enabled);
}

#[test]
fn ux_helpers_infer_project_name_natural_sort_inbox_cards_and_scopes() {
    use swarmoo_core::BindingScope;
    use swarmoo_gui::capabilities_view::format_binding_scope;
    use swarmoo_gui::controller::{infer_project_name_from_path, natural_sort_key};
    use swarmoo_gui::inbox_view::parse_inbox_card;
    use swarmoo_gui::palette::{build_palette_entries, filter_palette_entries};

    // 1. Auto-infer project name from typed/pasted repo paths.
    assert_eq!(infer_project_name_from_path("/Users/dfbb/Sites/project-1/"), "project-1");
    assert_eq!(infer_project_name_from_path("  /tmp/my-app  "), "my-app");
    assert_eq!(infer_project_name_from_path(""), "");

    // 2. Natural numeric project ordering (project-2 before project-10).
    let mut names = vec!["project-10", "project-2", "project-1", "project-9"];
    names.sort_by_key(|s| natural_sort_key(s));
    assert_eq!(names, vec!["project-1", "project-2", "project-9", "project-10"]);

    // 3. Human-readable Inbox card parsing (Decision options, Blocker UUID -> task title, Approval command).
    let mut ctrl = GuiController::new();
    let proj = Project {
        id: "proj-1".into(),
        name: "project-1".into(),
        primary_repo_path: PathBuf::from("/tmp/project-1"),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        template_source: None,
        config_json: "{}".into(),
    };
    let task = BlackboardTask {
        id: "task-abc123".into(),
        project_id: "proj-1".into(),
        swarm_id: None,
        title: "Security audit".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Full,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::Blocked,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    };
    ctrl.snapshot.projects = vec![proj.clone()];
    ctrl.snapshot.tasks = vec![task.clone()];
    ctrl.selected_project_id = Some("proj-1".into());

    let decision_item = InboxItem {
        id: "inb-dec".into(),
        project_id: Some("proj-1".into()),
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Decision,
        priority: 1,
        status: InboxStatus::Pending,
        payload_json: r#"{"question":"Use snake_case?","options":["snake_case","camelCase"],"bot":"Cody"}"#.into(),
        pow_evidence_json: None,
        created_at: 10,
    };
    let parsed_dec = parse_inbox_card(&decision_item, &ctrl.snapshot.projects, &[], &ctrl.snapshot.tasks);
    assert_eq!(parsed_dec.headline, "Use snake_case?");
    assert_eq!(parsed_dec.decision_options, vec!["snake_case", "camelCase"]);
    assert_eq!(parsed_dec.project_name.as_deref(), Some("project-1"));
    assert_eq!(parsed_dec.bot_label.as_deref(), Some("Cody"));

    let blocker_item = InboxItem {
        id: "inb-blk".into(),
        project_id: Some("proj-1".into()),
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Blocker,
        priority: 1,
        status: InboxStatus::Pending,
        payload_json: r#"{"task_id":"task-abc123","run_id":"run-999","blocker":"Missing exit code"}"#.into(),
        pow_evidence_json: None,
        created_at: 11,
    };
    let parsed_blk = parse_inbox_card(&blocker_item, &ctrl.snapshot.projects, &[], &ctrl.snapshot.tasks);
    assert_eq!(parsed_blk.headline, "Missing exit code");
    assert_eq!(
        parsed_blk.task_ref,
        Some(("task-abc123".into(), "Security audit".into()))
    );

    // 4. Human-readable BindingScope (zero raw Rust Debug UUIDs).
    let scope_txt = format_binding_scope(&ctrl, &BindingScope::Project("proj-1".into()));
    assert_eq!(scope_txt, "Project: project-1");
    assert!(!scope_txt.contains("proj-1"));

    // 5. Command palette fuzzy filtering includes navigation, actions, projects, and tasks.
    let entries = build_palette_entries(&ctrl);
    assert!(!filter_palette_entries(&entries, "security").is_empty());
    assert!(!filter_palette_entries(&entries, "capabilities").is_empty());

    // 6. Full-lane auto-spec keys support Unicode titles and never collide with existing Blackboard keys.
    use swarmoo_gui::tasks_view::{slugify_spec_key, unique_auto_spec_key};
    assert_eq!(slugify_spec_key(""), None);
    assert_eq!(slugify_spec_key("修复认证漏洞").as_deref(), Some("spec/修复认证漏洞"));
    assert_eq!(
        unique_auto_spec_key("修复认证漏洞", &["spec/修复认证漏洞"]),
        "spec/修复认证漏洞-2"
    );
    assert_eq!(
        unique_auto_spec_key("!!!", &["spec/task", "spec/task-2"]),
        "spec/task-3"
    );

    // 7. Localized Chinese Inbox card headlines eliminate hardcoded English leaks.
    use swarmoo_gui::inbox_view::parse_inbox_card_localized;
    let approval_item = InboxItem {
        id: "inb-app".into(),
        project_id: Some("proj-1".into()),
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Approval,
        priority: 1,
        status: InboxStatus::Pending,
        payload_json: r#"{"command":"git push origin main"}"#.into(),
        pow_evidence_json: None,
        created_at: 12,
    };
    let zh_app = parse_inbox_card_localized(
        Locale::Zh,
        &approval_item,
        &ctrl.snapshot.projects,
        &[],
        &ctrl.snapshot.tasks,
    );
    assert_eq!(zh_app.headline, "审批命令: git push origin main");

    // 8. + New Scenario template uses valid display_name field and list_capabilities fetches unfiltered skills.
    ctrl.capabilities_subtab = CapabilitiesSubTab::Scenarios;
    ctrl.start_new_capability_draft();
    assert!(ctrl.drafts.cap_editor_content.contains("display_name:"));
    assert!(!ctrl.drafts.cap_editor_content.contains("\nname:"));
    let _ = ctrl.drain_requests();
    ctrl.list_capabilities();
    let reqs = ctrl.drain_requests();
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::CapabilityList {
            kind: None,
            query: None,
            ..
        }
    )));
}

#[test]
fn t04_humanizes_inbox_error_codes_and_exposes_sidebar_toggle_in_palette() {
    use swarmoo_gui::inbox_view::parse_inbox_card_localized;
    use swarmoo_gui::palette::{build_palette_entries, filter_palette_entries};

    let cases = [
        (
            r#"{"kind":"worker_run_failed","error":"exit code 1"}"#,
            "Worker run failed",
            "Worker 执行失败",
        ),
        (
            r#"{"reason":"ratchet_failed"}"#,
            "Automated check (Ratchet) failed",
            "自动校验（Ratchet）失败",
        ),
        (
            r#"{"reason":"reviewer_missing_verdict"}"#,
            "Reviewer exited without submitting a verdict",
            "审校未提交评审结论",
        ),
        (
            r#"{"kind":"untrusted_skill_script"}"#,
            "Untrusted skill script requires approval",
            "未受信任的技能脚本等待审批",
        ),
    ];
    for (payload, en_part, zh_part) in cases {
        let item = InboxItem {
            id: "inb-err".into(),
            project_id: None,
            scope: InboxScope::User,
            target_bot_id: None,
            category: InboxCategory::Blocker,
            priority: 10,
            status: InboxStatus::Pending,
            payload_json: payload.into(),
            pow_evidence_json: None,
            created_at: 1,
        };
        let en = parse_inbox_card_localized(Locale::En, &item, &[], &[], &[]);
        let zh = parse_inbox_card_localized(Locale::Zh, &item, &[], &[], &[]);
        assert!(
            en.headline.contains(en_part) && !en.headline.contains('_'),
            "expected humanized EN headline containing {en_part}, got {:?}",
            en.headline
        );
        assert!(
            zh.headline.contains(zh_part) && !zh.headline.contains('_'),
            "expected humanized ZH headline containing {zh_part}, got {:?}",
            zh.headline
        );
    }

    let mut ctrl = GuiController::new();
    ctrl.last_resolved_inbox_id = Some("inb-prev".into());
    let entries = build_palette_entries(&ctrl);
    assert!(
        !filter_palette_entries(&entries, "sidebar").is_empty(),
        "palette must expose Cmd+B toggle sidebar command"
    );
    assert!(
        !filter_palette_entries(&entries, "undo").is_empty(),
        "palette must expose undo last inbox command when last_resolved_inbox_id is Some"
    );
}

#[test]
fn t04_race_guard_inbox_and_tasks_keyboard_triage_and_palette_commands() {
    use eframe::egui::Key;
    use swarmoo_gui::controller::FocusTarget;
    use swarmoo_gui::inbox_view::apply_inbox_key_action;
    use swarmoo_gui::palette::{
        PaletteCommand, build_palette_entries, execute_palette_command, filter_palette_entries,
    };
    use swarmoo_gui::tasks_view::{apply_tasks_key_nav, repo_supports_race};

    // 1. repo_supports_race rejects plain dir and unborn git repo, accepts committed git repo.
    let plain = tempfile::tempdir().unwrap();
    assert!(!repo_supports_race(plain.path()));
    let unborn = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(unborn.path().join(".git/refs/heads")).unwrap();
    std::fs::write(unborn.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    assert!(!repo_supports_race(unborn.path()));
    std::fs::write(
        unborn.path().join(".git/refs/heads/main"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
    assert!(repo_supports_race(unborn.path()));

    // 2. Tasks keyboard flow (j/k/c/Esc).
    let mut ctrl = GuiController::new();
    let vis = vec!["t1".to_string(), "t2".to_string()];
    assert!(apply_tasks_key_nav(&mut ctrl, &vis, Key::J));
    assert_eq!(ctrl.selected_task_id.as_deref(), Some("t1"));
    assert!(apply_tasks_key_nav(&mut ctrl, &vis, Key::J));
    assert_eq!(ctrl.selected_task_id.as_deref(), Some("t2"));
    assert!(apply_tasks_key_nav(&mut ctrl, &vis, Key::K));
    assert_eq!(ctrl.selected_task_id.as_deref(), Some("t1"));
    assert!(apply_tasks_key_nav(&mut ctrl, &vis, Key::C));
    assert_eq!(ctrl.focus_next, Some(FocusTarget::TaskTitle));
    assert!(apply_tasks_key_nav(&mut ctrl, &vis, Key::Escape));
    assert!(ctrl.selected_task_id.is_none());

    // 3. Inbox keyboard triage (j/k, 1..9 Decision, a Approve/Dismiss, r Reject, u Undo).
    let decision = InboxItem {
        id: "inb-dec".into(),
        project_id: None,
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Decision,
        priority: 50,
        status: InboxStatus::Pending,
        payload_json: r#"{"question":"Format?","options":["Flat","Nested"]}"#.into(),
        pow_evidence_json: None,
        created_at: 1,
    };
    let approval = InboxItem {
        id: "inb-app".into(),
        project_id: None,
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Approval,
        priority: 40,
        status: InboxStatus::Pending,
        payload_json: r#"{"command":"ls"}"#.into(),
        pow_evidence_json: None,
        created_at: 2,
    };
    let pending = vec![decision, approval];
    assert!(apply_inbox_key_action(&mut ctrl, &pending, &[], &[], &[], Key::Num2));
    assert!(apply_inbox_key_action(&mut ctrl, &pending, &[], &[], &[], Key::J));
    assert_eq!(ctrl.inbox_cursor, 1);
    assert!(apply_inbox_key_action(&mut ctrl, &pending, &[], &[], &[], Key::R));
    assert!(apply_inbox_key_action(&mut ctrl, &pending, &[], &[], &[], Key::A));
    ctrl.last_resolved_inbox_id = Some("inb-dec".into());
    assert!(apply_inbox_key_action(&mut ctrl, &pending, &[], &[], &[], Key::U));

    let reqs = ctrl.drain_requests();
    assert!(reqs.iter().any(|r| matches!(r, IpcRequest::InboxResolve { item_id, approved: true, note: Some(n) } if item_id == "inb-dec" && n == "choice: Nested")));
    assert!(reqs.iter().any(|r| matches!(r, IpcRequest::InboxResolve { item_id, approved: false, .. } if item_id == "inb-app")));
    assert!(reqs.iter().any(|r| matches!(r, IpcRequest::InboxResolve { item_id, approved: true, .. } if item_id == "inb-app")));
    assert!(reqs.iter().any(|r| matches!(r, IpcRequest::InboxReopen { item_id } if item_id == "inb-dec")));

    // 4. Palette ToggleSidebar & UndoLastInbox execution.
    let before = ctrl.sidebar_collapsed;
    let entries = build_palette_entries(&ctrl);
    let toggle_cmd = filter_palette_entries(&entries, "sidebar")[0].command.clone();
    assert!(matches!(toggle_cmd, PaletteCommand::ToggleSidebar));
    execute_palette_command(&mut ctrl, toggle_cmd);
    assert_eq!(ctrl.sidebar_collapsed, !before);
    let undo_cmd = filter_palette_entries(&entries, "undo")[0].command.clone();
    assert!(matches!(undo_cmd, PaletteCommand::UndoLastInbox));
    execute_palette_command(&mut ctrl, undo_cmd);
    assert!(ctrl.drain_requests().iter().any(|r| matches!(r, IpcRequest::InboxReopen { item_id } if item_id == "inb-dec")));
}

#[test]
fn r2b_palette_humanizes_pending_inbox_blocker_and_matches_bilingual_queries() {
    use swarmoo_gui::palette::{PaletteCommand, build_palette_entries, filter_palette_entries};

    let mut ctrl = GuiController::new();
    ctrl.snapshot.user_inbox.push(InboxItem {
        id: "inb-blk-1".into(),
        project_id: None,
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Blocker,
        priority: 50,
        status: InboxStatus::Pending,
        payload_json: r#"{"task_id":"task-3cf091d8","blocker":"worker_run_failed","summary":"Audit sysinfo.sh output format"}"#.into(),
        pow_evidence_json: None,
        created_at: 1,
    });

    ctrl.snapshot.user_inbox.push(InboxItem {
        id: "inb-blk-raw".into(),
        project_id: None,
        scope: InboxScope::User,
        target_bot_id: None,
        category: InboxCategory::Blocker,
        priority: 49,
        status: InboxStatus::Pending,
        payload_json: r#"{"task_id":"task-999","blocker":"worker_run_failed"}"#.into(),
        pow_evidence_json: None,
        created_at: 2,
    });

    for (loc, expected_prefix, queries) in [
        (Locale::En, "Worker run failed", ["task", "blocker"]),
        (Locale::Zh, "Worker 执行失败", ["任务", "阻塞"]),
    ] {
        ctrl.locale = loc;
        let entries = build_palette_entries(&ctrl);
        let row = entries
            .iter()
            .find(|e| matches!(&e.command, PaletteCommand::OpenInboxItem { item_id, .. } if item_id == "inb-blk-1"))
            .expect("pending inbox item must appear in palette");
        assert!(
            !row.label.contains('{')
                && !row.label.contains("task_id")
                && !row.label.contains("worker_run_failed"),
            "palette label must not leak raw JSON or machine code: {:?}",
            row.label
        );
        assert!(
            row.label.contains(expected_prefix) && row.label.contains("Audit sysinfo.sh output format"),
            "expected humanized label containing {expected_prefix} and summary, got {:?}",
            row.label
        );
        let raw_row = entries
            .iter()
            .find(|e| matches!(&e.command, PaletteCommand::OpenInboxItem { item_id, .. } if item_id == "inb-blk-raw"))
            .expect("summaryless blocker must appear in palette");
        assert!(
            raw_row.label.starts_with(expected_prefix)
                && !raw_row.label.contains('{')
                && !raw_row.label.contains("worker_run_failed"),
            "summaryless blocker leaked raw JSON/code: {:?}",
            raw_row.label
        );
        for q in queries {
            assert!(
                filter_palette_entries(&entries, q)
                    .iter()
                    .any(|e| matches!(&e.command, PaletteCommand::OpenInboxItem { item_id, .. } if item_id == "inb-blk-1")),
                "expected query {q:?} in {loc:?} to match humanized inbox item"
            );
        }
    }
}

#[test]
fn pass1_open_capability_coerces_builtin_and_composer_validates_before_spec() {
    use swarmoo_gui::palette::{PaletteCommand, execute_palette_command};

    let mut ctrl = GuiController::new();
    ctrl.cap_editor_dirty = true;
    ctrl.drafts.cap_skill_file_tab = 2;
    ctrl.drafts.cap_selected_layer = AssetLayer::Global;
    execute_palette_command(
        &mut ctrl,
        PaletteCommand::OpenCapability {
            kind: CapabilityKind::Skill,
            id: "tdd-seam".into(),
            layer: AssetLayer::Builtin,
        },
    );
    assert_eq!(ctrl.drafts.cap_selected_layer, AssetLayer::Global);
    assert!(!ctrl.cap_editor_dirty);
    assert_eq!(ctrl.drafts.cap_skill_file_tab, 0);
    let reqs = ctrl.drain_requests();
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::CapabilityVersions {
            kind: CapabilityKind::Skill,
            id,
            layer: AssetLayer::Global,
            ..
        } if id == "tdd-seam"
    )));

    // Project layer preserved when coercing Builtin with an active project.
    ctrl.snapshot.projects.push(Project {
        id: "proj-act".into(),
        name: "Active".into(),
        primary_repo_path: PathBuf::from("/tmp/act"),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        template_source: None,
        config_json: serde_json::json!({}),
    });
    ctrl.selected_project_id = Some("proj-act".into());
    ctrl.drafts.cap_selected_layer = AssetLayer::Project;
    execute_palette_command(
        &mut ctrl,
        PaletteCommand::OpenCapability {
            kind: CapabilityKind::Skill,
            id: "tdd-seam".into(),
            layer: AssetLayer::Builtin,
        },
    );
    assert_eq!(ctrl.drafts.cap_selected_layer, AssetLayer::Project);

    // Task composer pre-validates write_allowlist and deps before writing Full spec notes.
    use swarmoo_gui::tasks_view::validate_task_composer_inputs;
    let existing = vec![BlackboardTask {
        id: "t-known".into(),
        project_id: "proj-act".into(),
        swarm_id: None,
        title: "Known".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Fast,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::Done,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    }];
    assert!(validate_task_composer_inputs("proj-act", &["/etc/passwd".into()], &[], &existing, false).is_err());
    assert!(validate_task_composer_inputs("proj-act", &["../outside".into()], &[], &existing, false).is_err());
    assert!(validate_task_composer_inputs("proj-act", &["src/**".into()], &["t-missing".into()], &existing, false).is_err());
    assert!(validate_task_composer_inputs("proj-act", &["src/**".into()], &["t-known".into()], &existing, false).is_ok());
}

#[test]
fn kanban_three_way_tabs_orchestration_events_responses_and_controls() {
    use swarmoo_core::{
        AuditLayer, AuditSnapshotRef, AuditVerdict, BudgetTopUp, CompletionCriterion,
        DeterministicTruthLayer, DistilledContextLayer, DistillerStatus, GenerationHandoff,
        HandoffKind, LandingStatus, MergePolicy, MilestoneExecutionMode, MilestoneRecord,
        MilestoneStatus, OrchestrationConfig, OrchestrationRunDetail, OrchestrationRunStatus,
        OrchestrationRunSummary, OrchestrationStartSpec, OrchestrationStrategy,
        OrchestrationStrategyInput, ProposedRatchet, ProposedRatchetStatus, RatchetSpec,
        ReviewSeverity, SwarmBusKind, SwarmBusMessage,
    };
    use swarmoo_gui::palette::{PaletteCommand, execute_palette_command};

    let mut ctrl = GuiController::new();
    ctrl.snapshot.projects.push(Project {
        id: "proj-orch".into(),
        name: "OrchProj".into(),
        primary_repo_path: PathBuf::from("/tmp/orch"),
        readonly_repos: vec![],
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        template_source: None,
        config_json: serde_json::json!({}),
    });
    ctrl.selected_project_id = Some("proj-orch".into());

    // Preserve Tasks = 0, Blackboard = 1, and add Runs = 2.
    ctrl.open_task_board();
    assert_eq!(ctrl.active_tab, NavTab::Kanban);
    assert_eq!(ctrl.drafts.bb_subtab, 0);

    ctrl.open_blackboard();
    assert_eq!(ctrl.active_tab, NavTab::Kanban);
    assert_eq!(ctrl.drafts.bb_subtab, 1);

    execute_palette_command(&mut ctrl, PaletteCommand::OpenBlackboard);
    assert_eq!(ctrl.active_tab, NavTab::Kanban);
    assert_eq!(ctrl.drafts.bb_subtab, 1);

    ctrl.open_runs();
    assert_eq!(ctrl.active_tab, NavTab::Kanban);
    assert_eq!(ctrl.drafts.bb_subtab, 2);
    let _ = ctrl.drain_requests();

    // Kanban task board excludes internal orchestration tasks (orchestration_run_id IS NOT NULL).
    let make_task = |id: &str, orch_id: Option<&str>| BlackboardTask {
        id: id.into(),
        project_id: "proj-orch".into(),
        swarm_id: None,
        title: format!("Task {id}"),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![],
        ratchets: vec![],
        spec_key: None,
        race_engines: vec![],
        active_run_ids: vec![],
        winner_run_id: None,
        resolved_bundle_hash: None,
        assignee_bot_id: None,
        branch: None,
        status: TaskStatus::Pending,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: orch_id.map(str::to_string),
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    };
    ctrl.snapshot.tasks = vec![
        make_task("t-plain", None),
        make_task("t-swarm", Some("orch-1")),
    ];
    let cols = ctrl.kanban_columns();
    assert_eq!(cols.pending.len(), 1);
    assert_eq!(cols.pending[0].id, "t-plain");

    let summary = OrchestrationRunSummary {
        id: "orch-1".into(),
        project_id: "proj-orch".into(),
        strategy: OrchestrationStrategy::Teamwork,
        entry_alias: Some("goal".into()),
        objective: "Ship orchestration UI".into(),
        status: OrchestrationRunStatus::Running,
        paused_from_status: None,
        pause_reason: None,
        stop_reason: None,
        branch: Some("swarmoo/orch/orch-1".into()),
        landing_status: Some(LandingStatus::KeepBranch {
            branch: Some("swarmoo/orch/orch-1".into()),
        }),
        current_round: 1,
        current_generation: 1,
        milestones_completed: 0,
        milestones_total: 2,
        total_input_tokens: 100,
        total_output_tokens: 50,
        created_at: 10,
        updated_at: 20,
        finished_at: None,
    };

    // OrchestrationUpdated inserts into snapshot.orchestrations.
    ctrl.apply_event(IpcEvent::OrchestrationUpdated(summary.clone()));
    assert_eq!(ctrl.snapshot.orchestrations.len(), 1);
    assert_eq!(ctrl.snapshot.orchestrations[0].id, "orch-1");

    // Selecting an orchestration fetches detail, Swarm Bus, and scoped WorkerRuns.
    ctrl.select_orchestration("orch-1");
    let reqs = ctrl.drain_requests();
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::OrchestrationGet { run_id } if run_id == "orch-1"
    )));
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::SwarmBusRead { run_id, .. } if run_id == "orch-1"
    )));
    assert!(reqs.iter().any(|r| matches!(
        r,
        IpcRequest::WorkerRunList {
            orchestration_run_id: Some(oid),
            ..
        } if oid == "orch-1"
    )));

    // OrchestrationRun response populates selected detail, handoff cache, and worker runs.
    let handoff = GenerationHandoff {
        id: "hf-1".into(),
        run_id: "orch-1".into(),
        generation_from: 1,
        generation_to: 2,
        handoff_kind: HandoffKind::GenerationRotation,
        format_version: 1,
        truth: DeterministicTruthLayer {
            format_version: 1,
            run_id: "orch-1".into(),
            generation_from: 1,
            generation_to: 2,
            handoff_kind: HandoffKind::GenerationRotation,
            immutable_goal: "Ship orchestration UI".into(),
            hard_constraints: vec!["No raw JSON dumps".into()],
            completed_milestone_ids: Default::default(),
            completed_task_ids: Default::default(),
            remaining_milestone_ids: ["ms-1".into(), "ms-2".into()].into_iter().collect(),
            remaining_task_ids: Default::default(),
            branch: Some("swarmoo/orch/orch-1".into()),
            base_commit_sha: Some("abc123".into()),
            head_commit_sha: Some("def456".into()),
            checkpoint_commits: vec![],
            git_diff_stat: "2 files changed".into(),
            diff_digest: "deadbeef".into(),
            ratchet_ledger: vec![],
            audit_ledger: vec![],
        },
        truth_sha256: "a".repeat(64),
        distilled: Some(DistilledContextLayer {
            key_decisions: vec!["Preserve Blackboard=1".into()],
            dead_ends: vec![],
            open_risks: vec![],
            recommended_next_action: Some("Wire Runs detail drawer".into()),
        }),
        distiller_status: DistillerStatus::Succeeded,
        created_at: 30,
    };
    let orch_worker = WorkerRunRecord {
        id: "wr-orch-1".into(),
        project_id: "proj-orch".into(),
        task_id: "t-swarm".into(),
        parent_run_id: None,
        attempt: 1,
        role: WorkerRunRole::Implementer,
        engine: EngineKind::Codex,
        model: None,
        effort: None,
        cli_session_id: None,
        worktree_path: "/tmp/wt".into(),
        branch: Some("swarmoo/orch/orch-1".into()),
        bundle_hash: "b".repeat(64),
        read_only: false,
        status: WorkerRunStatus::Running,
        exit_code: None,
        input_tokens: 0,
        output_tokens: 0,
        fallback_warning: None,
        error_summary: None,
        started_at: 10,
        finished_at: None,
        orchestration_run_id: Some("orch-1".into()),
        milestone_id: Some("ms-1".into()),
        generation: Some(1),
    };
    let ms1 = MilestoneRecord {
        run_id: "orch-1".into(),
        id: "ms-1".into(),
        seq_order: 1,
        title: "Build Runs View".into(),
        description: String::new(),
        deps: vec![],
        execution_mode: MilestoneExecutionMode::SingleWorker,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        protected_paths: vec![],
        allow_test_modification: false,
        required_audit_layers: vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance],
        criteria: vec![CompletionCriterion::CleanGitStatus],
        ratchet_ids: vec![],
        status: MilestoneStatus::Running,
        audit_attempts: 0,
        audit_base_commit_sha: None,
        checkpoint_commit_sha: None,
        worktree_path: None,
        updated_at: 20,
    };
    let detail = OrchestrationRunDetail {
        summary: summary.clone(),
        constraints: vec!["No raw JSON dumps".into()],
        paused_cursor_json: None,
        audit_config_version: 1,
        config: OrchestrationConfig {
            merge_policy: MergePolicy::KeepBranch,
            ..OrchestrationConfig::default()
        },
        base_commit_sha: Some("abc123".into()),
        best_verified_commit_sha: None,
        consecutive_plateau_rounds: 0,
        last_diff_digest: None,
        external_artifacts_dir: Some(PathBuf::from("/tmp/artifacts/orch-1")),
        milestones: vec![ms1.clone()],
        generations: vec![],
        latest_handoff: Some(handoff.clone()),
        audit_verdicts: vec![],
        proposed_ratchets: vec![],
        worker_runs: vec![orch_worker.clone()],
    };
    ctrl.apply_response(
        IpcRequest::OrchestrationGet {
            run_id: "orch-1".into(),
        },
        IpcResponse::OrchestrationRun(detail),
    );
    assert_eq!(ctrl.selected_orchestration.as_ref().unwrap().summary.id, "orch-1");
    assert_eq!(ctrl.orchestration_handoffs["orch-1"].len(), 1);
    assert_eq!(ctrl.orchestration_worker_runs["orch-1"].len(), 1);

    // Scoped WorkerRunList must NOT clobber snapshot.active_runs.
    ctrl.snapshot.active_runs = vec![];
    ctrl.apply_response(
        IpcRequest::WorkerRunList {
            project_id: None,
            task_id: None,
            orchestration_run_id: Some("orch-1".into()),
            status: None,
            limit: None,
        },
        IpcResponse::WorkerRuns(vec![orch_worker]),
    );
    assert!(ctrl.snapshot.active_runs.is_empty());
    assert_eq!(ctrl.orchestration_worker_runs["orch-1"].len(), 1);

    // Remaining 4 orchestration IpcEvents update live state cleanly.
    let mut ms1_done = ms1;
    ms1_done.status = MilestoneStatus::Completed;
    ms1_done.checkpoint_commit_sha = Some("cafe1234".into());
    ctrl.apply_event(IpcEvent::OrchestrationMilestoneUpdated {
        run_id: "orch-1".into(),
        milestone: ms1_done,
    });
    assert_eq!(
        ctrl.selected_orchestration.as_ref().unwrap().milestones[0].status,
        MilestoneStatus::Completed
    );
    assert_eq!(ctrl.snapshot.orchestrations[0].milestones_completed, 1);

    ctrl.apply_event(IpcEvent::OrchestrationGenerationRotated {
        run_id: "orch-1".into(),
        generation: 2,
        reason: "token_ratio".into(),
        handoff_id: "hf-2".into(),
    });
    assert_eq!(ctrl.snapshot.orchestrations[0].current_generation, 2);
    let rot_reqs = ctrl.drain_requests();
    assert!(rot_reqs.iter().any(|r| matches!(
        r,
        IpcRequest::OrchestrationHandoffGet {
            run_id,
            handoff_id: Some(hid),
            ..
        } if run_id == "orch-1" && hid == "hf-2"
    )));

    ctrl.apply_event(IpcEvent::OrchestrationAuditRecorded {
        run_id: "orch-1".into(),
        milestone_scope: "ms-1".into(),
        layer: AuditLayer::SpecConformance,
        attempt: 1,
        approved: false,
    });
    let aud_reqs = ctrl.drain_requests();
    assert!(aud_reqs.iter().any(|r| matches!(
        r,
        IpcRequest::OrchestrationGet { run_id } if run_id == "orch-1"
    )));

    let bus_msg = SwarmBusMessage {
        run_id: "orch-1".into(),
        seq: 1,
        channel: "general".into(),
        sender_id: "worker-1".into(),
        kind: SwarmBusKind::Progress,
        content: "Halfway done".into(),
        mentions: vec!["human".into()],
        reply_to_seq: None,
        requires_ack: false,
        acked_by: vec![],
        created_at: 40,
    };
    ctrl.apply_event(IpcEvent::SwarmBusMessageAdded(bus_msg.clone()));
    // Duplicate seq is deduplicated.
    ctrl.apply_event(IpcEvent::SwarmBusMessageAdded(bus_msg.clone()));
    assert_eq!(ctrl.orchestration_bus["orch-1"].len(), 1);

    // Remaining orchestration IpcResponses update caches.
    ctrl.apply_response(
        IpcRequest::OrchestrationHandoffGet {
            run_id: "orch-1".into(),
            generation: Some(2),
            handoff_id: Some("hf-2".into()),
        },
        IpcResponse::GenerationHandoff(Some(GenerationHandoff {
            id: "hf-2".into(),
            ..handoff
        })),
    );
    assert_eq!(ctrl.orchestration_handoffs["orch-1"].len(), 2);

    let verdict = AuditVerdict {
        id: "av-1".into(),
        run_id: "orch-1".into(),
        milestone_scope: "ms-1".into(),
        audit_attempt: 1,
        layer: AuditLayer::SpecConformance,
        snapshot: AuditSnapshotRef {
            audited_diff_digest: "deadbeef".into(),
            audited_base_commit_sha: None,
            audit_config_version: 1,
        },
        superseded: false,
        auditor_run_id: Some("aud-1".into()),
        auditor_engine: Some(EngineKind::ClaudeCode),
        approved: false,
        winner_candidate: None,
        summary: "Missing fallback notice".into(),
        findings: vec![ReviewFinding {
            severity: ReviewSeverity::Blocker,
            file: Some("inbox_view.rs".into()),
            line: Some(12),
            rationale: "Show fallback notice".into(),
            adjudication: None,
            adjudication_note: None,
        }],
        evidence_json: serde_json::json!({}),
        created_at: 50,
    };
    ctrl.apply_response(
        IpcRequest::OrchestrationAdjudicateFinding {
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::SpecConformance,
            finding_index: 0,
            adjudication: FindingAdjudication::Accept,
            note: None,
        },
        IpcResponse::AuditVerdict(verdict),
    );
    assert_eq!(
        ctrl.selected_orchestration.as_ref().unwrap().audit_verdicts.len(),
        1
    );

    let prat = ProposedRatchet {
        id: "prat-1".into(),
        run_id: "orch-1".into(),
        milestone_id: Some("ms-1".into()),
        proposed_by_run_id: "planner-1".into(),
        ratchet: RatchetSpec {
            id: "cargo-check".into(),
            command: "cargo".into(),
            args: vec!["check".into()],
            timeout_secs: 60,
            working_subdir: Some("crates/swarmoo-gui".into()),
        },
        rationale: "Verify compile".into(),
        status: ProposedRatchetStatus::PendingApproval,
        inbox_item_id: Some("inb-1".into()),
        resolved_by: None,
        resolved_at: None,
        created_at: 45,
    };
    ctrl.apply_response(
        IpcRequest::OrchestrationApproveRatchet {
            run_id: "orch-1".into(),
            proposed_ratchet_id: "prat-1".into(),
            approved: true,
            note: None,
        },
        IpcResponse::ProposedRatchet(prat),
    );
    assert_eq!(
        ctrl.selected_orchestration
            .as_ref()
            .unwrap()
            .proposed_ratchets
            .len(),
        1
    );

    let bus2 = SwarmBusMessage {
        seq: 2,
        content: "Acked".into(),
        ..bus_msg
    };
    ctrl.apply_response(
        IpcRequest::SwarmBusPost {
            run_id: "orch-1".into(),
            channel: Some("general".into()),
            kind: SwarmBusKind::Done,
            content: "Acked".into(),
            mentions: vec![],
            reply_to_seq: Some(1),
            requires_ack: Some(false),
        },
        IpcResponse::SwarmBusMessage(bus2),
    );
    assert_eq!(ctrl.orchestration_bus["orch-1"].len(), 2);

    // Control helpers enqueue exact 1:1 IpcRequest variants.
    let spec = OrchestrationStartSpec {
        project_id: "proj-orch".into(),
        strategy: OrchestrationStrategyInput::Goal,
        objective: "Ship it".into(),
        constraints: vec![],
        spec_key: None,
        criteria: vec![CompletionCriterion::CleanGitStatus],
        inline_ratchets: vec![],
        milestones: vec![],
        swarm_tasks: vec![],
        config: OrchestrationConfig::default(),
    };
    ctrl.start_orchestration(spec);
    ctrl.pause_orchestration("orch-1", Some("break".into()));
    ctrl.resume_orchestration(
        "orch-1",
        Some("continue".into()),
        vec!["no panics".into()],
        Some(BudgetTopUp {
            extra_rounds: Some(2),
            ..BudgetTopUp::default()
        }),
        None,
    );
    ctrl.rotate_orchestration("orch-1", Some("manual".into()));
    ctrl.cancel_orchestration("orch-1");
    ctrl.approve_orchestration_plan("orch-1", true, None);
    ctrl.approve_proposed_ratchet("orch-1", "prat-1", false, Some("no".into()));
    ctrl.adjudicate_orchestration_finding(
        "orch-1",
        "ms-1",
        1,
        AuditLayer::SpecConformance,
        0,
        FindingAdjudication::Drop,
        Some("false positive".into()),
    );
    ctrl.post_swarm_bus(
        "orch-1",
        Some("general".into()),
        SwarmBusKind::Challenge,
        "Check edge case",
        vec!["worker-1".into()],
        None,
        Some(true),
    );
    ctrl.ack_swarm_bus("orch-1", 2);

    let dispatched = ctrl.drain_requests();
    assert_eq!(dispatched.len(), 10);
    assert!(matches!(dispatched[0], IpcRequest::OrchestrationStart(_)));
    assert!(matches!(dispatched[1], IpcRequest::OrchestrationPause { .. }));
    assert!(matches!(dispatched[2], IpcRequest::OrchestrationResume { .. }));
    assert!(matches!(dispatched[3], IpcRequest::OrchestrationRotate { .. }));
    assert!(matches!(dispatched[4], IpcRequest::OrchestrationCancel { .. }));
    assert!(matches!(dispatched[5], IpcRequest::OrchestrationApprovePlan { .. }));
    assert!(matches!(dispatched[6], IpcRequest::OrchestrationApproveRatchet { .. }));
    assert!(matches!(dispatched[7], IpcRequest::OrchestrationAdjudicateFinding { .. }));
    assert!(matches!(dispatched[8], IpcRequest::SwarmBusPost { .. }));
    assert!(matches!(dispatched[9], IpcRequest::SwarmBusAck { seq: 2, .. }));
}

#[test]
fn runs_composer_builds_validated_start_spec_and_audit_badges() {
    use swarmoo_core::{
        AuditLayer, AuditSnapshotRef, AuditVerdict, CompletionCriterion, MergePolicy,
        MilestoneExecutionMode, MilestoneRecord, MilestoneStatus, OrchestrationStrategyInput,
    };
    use swarmoo_gui::controller::FormDrafts;
    use swarmoo_gui::runs_view::{
        AuditBadgeState, build_orchestration_start_spec, milestone_audit_badges,
    };

    let mut drafts = FormDrafts::default();
    drafts.orch_strategy = OrchestrationStrategyInput::Goal;
    drafts.orch_objective = "   ".into();
    assert!(build_orchestration_start_spec("proj-1", &drafts, false).is_err());

    drafts.orch_objective = "Deliver feature X".into();
    drafts.orch_criteria_text = "".into();
    assert!(build_orchestration_start_spec("proj-1", &drafts, false).is_err());

    drafts.orch_criteria_text = "clean_git".into();
    drafts.orch_explore_candidates = "4".into();
    assert!(build_orchestration_start_spec("proj-1", &drafts, false).is_err());

    drafts.orch_explore_candidates = "2".into();
    drafts.orch_criteria_text = "clean_git\nfile:README.md\nratchet:cargo-test\nmax_diff:200\nbb:arch_v1".into();
    drafts.orch_constraints = "No panics, Keep API compatible".into();
    drafts.orch_protected_paths = "Cargo.lock, .github/**".into();
    drafts.orch_allow_test_mod = true;
    drafts.orch_merge_policy = MergePolicy::FastForwardBase;
    drafts.orch_max_rounds = "6".into();
    drafts.orch_max_generations = "12".into();
    drafts.orch_max_parallel = "3".into();
    drafts.orch_max_audit_attempts = "4".into();
    drafts.orch_max_total_tokens = "250000".into();
    drafts.orch_max_total_wall_clock_secs = "1800".into();

    let spec = build_orchestration_start_spec("proj-1", &drafts, false).expect("valid spec");
    assert_eq!(spec.project_id, "proj-1");
    assert_eq!(spec.strategy, OrchestrationStrategyInput::Goal);
    assert_eq!(spec.objective, "Deliver feature X");
    assert_eq!(spec.criteria.len(), 5);
    assert!(matches!(spec.criteria[0], CompletionCriterion::CleanGitStatus));
    assert!(matches!(spec.criteria[1], CompletionCriterion::FileExists { ref path } if path == "README.md"));
    assert!(matches!(spec.criteria[2], CompletionCriterion::RatchetPass { ref ratchet_id } if ratchet_id == "cargo-test"));
    assert!(matches!(spec.criteria[3], CompletionCriterion::MaxDiffLines { max_lines: 200 }));
    assert!(matches!(spec.criteria[4], CompletionCriterion::BlackboardKeyPresent { ref key, .. } if key == "arch_v1"));
    assert_eq!(spec.constraints, vec!["No panics", "Keep API compatible"]);
    assert_eq!(spec.config.protected_paths, vec!["Cargo.lock", ".github/**"]);
    assert!(spec.config.allow_test_modification);
    assert_eq!(spec.config.merge_policy, MergePolicy::FastForwardBase);
    assert_eq!(spec.config.explore_candidates, 2);
    assert_eq!(spec.config.max_rounds, 6);
    assert_eq!(spec.config.max_generations, 12);
    assert_eq!(spec.config.max_parallel_workers, 3);
    assert_eq!(spec.config.max_audit_attempts, 4);
    assert_eq!(spec.config.max_total_tokens, Some(250_000));
    assert_eq!(spec.config.max_total_wall_clock_secs, Some(1800));

    // Superseded verdicts must NOT override latest verdict or falsely show Passed.
    let ms = MilestoneRecord {
        run_id: "orch-1".into(),
        id: "ms-1".into(),
        seq_order: 1,
        title: "M1".into(),
        description: String::new(),
        deps: vec![],
        execution_mode: MilestoneExecutionMode::SingleWorker,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        protected_paths: vec![],
        allow_test_modification: false,
        required_audit_layers: vec![
            AuditLayer::DeterministicRatchet,
            AuditLayer::SpecConformance,
            AuditLayer::AdversarialAudit,
        ],
        criteria: vec![],
        ratchet_ids: vec![],
        status: MilestoneStatus::Auditing,
        audit_attempts: 2,
        audit_base_commit_sha: None,
        checkpoint_commit_sha: None,
        worktree_path: None,
        updated_at: 1,
    };
    let verdicts = vec![
        AuditVerdict {
            id: "v1".into(),
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::DeterministicRatchet,
            snapshot: AuditSnapshotRef {
                audited_diff_digest: "old".into(),
                audited_base_commit_sha: None,
                audit_config_version: 1,
            },
            superseded: true,
            auditor_run_id: None,
            auditor_engine: None,
            approved: true,
            winner_candidate: None,
            summary: "old pass".into(),
            findings: vec![],
            evidence_json: serde_json::json!({}),
            created_at: 1,
        },
        AuditVerdict {
            id: "v2".into(),
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 2,
            layer: AuditLayer::DeterministicRatchet,
            snapshot: AuditSnapshotRef {
                audited_diff_digest: "new".into(),
                audited_base_commit_sha: None,
                audit_config_version: 1,
            },
            superseded: false,
            auditor_run_id: None,
            auditor_engine: None,
            approved: true,
            winner_candidate: None,
            summary: "pass".into(),
            findings: vec![],
            evidence_json: serde_json::json!({}),
            created_at: 2,
        },
        AuditVerdict {
            id: "v3".into(),
            run_id: "orch-1".into(),
            milestone_scope: "ms-1".into(),
            audit_attempt: 2,
            layer: AuditLayer::SpecConformance,
            snapshot: AuditSnapshotRef {
                audited_diff_digest: "new".into(),
                audited_base_commit_sha: None,
                audit_config_version: 1,
            },
            superseded: false,
            auditor_run_id: None,
            auditor_engine: None,
            approved: false,
            winner_candidate: None,
            summary: "blocked".into(),
            findings: vec![],
            evidence_json: serde_json::json!({}),
            created_at: 3,
        },
    ];
    let badges = milestone_audit_badges(&ms, &verdicts);
    assert_eq!(badges, vec![
        (AuditLayer::DeterministicRatchet, AuditBadgeState::Passed),
        (AuditLayer::SpecConformance, AuditBadgeState::Blocked),
        (AuditLayer::AdversarialAudit, AuditBadgeState::Pending),
    ]);
}

#[test]
fn inbox_cards_parse_and_route_orchestration_approvals_escalations_and_deliverables() {
    use swarmoo_gui::inbox_view::{apply_inbox_key_action, parse_inbox_card_localized};

    let make_item = |id: &str, cat: InboxCategory, payload: serde_json::Value| InboxItem {
        id: id.into(),
        scope: InboxScope::User,
        project_id: Some("proj-1".into()),
        target_bot_id: None,
        category: cat,
        priority: 10,
        status: InboxStatus::Pending,
        payload_json: payload.to_string(),
        pow_evidence_json: None,
        created_at: 100,
    };

    let plan_item = make_item(
        "inb-plan",
        InboxCategory::Approval,
        serde_json::json!({
            "kind": "orchestration_plan_approval",
            "run_id": "orch-1",
            "summary": "Split into 3 milestones"
        }),
    );
    let ratchet_item = make_item(
        "inb-rat",
        InboxCategory::Approval,
        serde_json::json!({
            "kind": "proposed_ratchet_approval",
            "run_id": "orch-1",
            "milestone_id": "ms-1",
            "proposed_ratchet_id": "prat-1",
            "ratchet": {
                "id": "cargo-check",
                "command": "cargo",
                "args": ["test", "--offline"],
                "timeout_secs": 120,
                "working_subdir": "crates/swarmoo-gui"
            },
            "rationale": "Verify GUI tests pass"
        }),
    );
    let esc_item = make_item(
        "inb-esc",
        InboxCategory::Blocker,
        serde_json::json!({
            "kind": "milestone_audit_escalated",
            "run_id": "orch-1",
            "milestone_id": "ms-2",
            "audit_attempts": 3
        }),
    );
    let deliv_item = make_item(
        "inb-deliv",
        InboxCategory::Deliverable,
        serde_json::json!({
            "kind": "orchestration_deliverable",
            "run_id": "orch-1",
            "strategy": "teamwork",
            "entry_alias": "goal",
            "branch": "swarmoo/orch/orch-1",
            "landing_status": {
                "status": "fallback_keep_branch",
                "branch": "swarmoo/orch/orch-1",
                "reason": "base worktree dirty"
            }
        }),
    );

    let p_en = parse_inbox_card_localized(Locale::En, &plan_item, &[], &[], &[]);
    assert!(p_en.headline.contains("Plan Approval"));
    assert!(p_en.headline.contains("Split into 3 milestones"));
    assert_eq!(p_en.orchestration_run_id.as_deref(), Some("orch-1"));

    let p_zh = parse_inbox_card_localized(Locale::Zh, &plan_item, &[], &[], &[]);
    assert!(p_zh.headline.contains("计划审批"));

    let r_en = parse_inbox_card_localized(Locale::En, &ratchet_item, &[], &[], &[]);
    assert!(r_en.headline.contains("Proposed Ratchet Approval"));
    assert_eq!(r_en.command_preview.as_deref(), Some("cargo test --offline"));
    assert_eq!(r_en.working_subdir.as_deref(), Some("crates/swarmoo-gui"));
    assert_eq!(r_en.orchestration_run_id.as_deref(), Some("orch-1"));

    let e_en = parse_inbox_card_localized(Locale::En, &esc_item, &[], &[], &[]);
    assert!(e_en.headline.contains("Orchestration Escalation"));
    assert!(e_en.headline.contains("ms-2"));
    assert_eq!(e_en.orchestration_run_id.as_deref(), Some("orch-1"));

    let d_en = parse_inbox_card_localized(Locale::En, &deliv_item, &[], &[], &[]);
    assert!(d_en.headline.contains("Orchestration Deliverable"));
    assert_eq!(d_en.branch_name.as_deref(), Some("swarmoo/orch/orch-1"));
    assert_eq!(d_en.landing_fallback_reason.as_deref(), Some("base worktree dirty"));
    assert_eq!(d_en.orchestration_run_id.as_deref(), Some("orch-1"));

    // Keyboard 'o' jumps straight to Kanban -> Runs for orchestration cards, and 'a' dispatches atomic InboxResolve.
    let mut ctrl = GuiController::new();
    ctrl.snapshot.user_inbox = vec![plan_item.clone()];
    let opened = apply_inbox_key_action(
        &mut ctrl,
        &[plan_item.clone()],
        &[],
        &[],
        &[],
        eframe::egui::Key::O,
    );
    assert!(opened);
    assert_eq!(ctrl.active_tab, NavTab::Kanban);
    assert_eq!(ctrl.drafts.bb_subtab, 2);
    assert_eq!(ctrl.selected_orchestration_id.as_deref(), Some("orch-1"));
    let _ = ctrl.drain_requests();

    assert!(apply_inbox_key_action(
        &mut ctrl,
        &[plan_item],
        &[],
        &[],
        &[],
        eframe::egui::Key::A,
    ));
    let reqs = ctrl.drain_requests();
    assert!(matches!(
        reqs.as_slice(),
        [IpcRequest::InboxResolve { item_id, approved: true, .. }] if item_id == "inb-plan"
    ));
}
