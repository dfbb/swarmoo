use std::time::Duration;

use swarmoo_cli_adapter::{
    DeliveryPlan, SUBMIT_DELAY, StateDetector, load_embedded_manifest, plan_injection,
};
use swarmoo_core::{BotState, EngineKind};
use swarmoo_vt::Terminal;

#[test]
fn embedded_manifests_load_for_all_six_engines_and_detect_all_ten_states() {
    for engine in [
        EngineKind::ClaudeCode,
        EngineKind::Codex,
        EngineKind::Agy,
        EngineKind::OpenCode,
        EngineKind::Pi,
        EngineKind::DshTui,
    ] {
        let m = load_embedded_manifest(engine);
        assert!(!m.id.is_empty());
        assert!(!m.rules.is_empty());
    }

    let cases: &[(EngineKind, &[u8], BotState)] = &[
        (
            EngineKind::ClaudeCode,
            b"\x1b]0;Action Required\x07Do you want to proceed? esc to cancel",
            BotState::WaitingHuman,
        ),
        (
            EngineKind::Codex,
            b"\x1b]0;\xe2\xa0\x8b Working\x07Thinking about plan...",
            BotState::Thinking,
        ),
        (
            EngineKind::Agy,
            b"Editing src/main.rs\r\nWriting patch...",
            BotState::Coding,
        ),
        (
            EngineKind::OpenCode,
            b"Running cargo test\r\nesc to interrupt",
            BotState::Running,
        ),
        (
            EngineKind::Pi,
            b"Posted to inbox [communicating]",
            BotState::Communicating,
        ),
        (
            EngineKind::DshTui,
            b"Reviewing diff file:line",
            BotState::Reviewing,
        ),
        (
            EngineKind::ClaudeCode,
            b"Task complete [done]",
            BotState::Done,
        ),
        (
            EngineKind::Codex,
            b"Error: rate limit exceeded",
            BotState::Error,
        ),
        (
            EngineKind::Agy,
            b"Session sleeping until reset",
            BotState::Sleeping,
        ),
        (
            EngineKind::Pi,
            b"ready> ",
            BotState::Idle,
        ),
    ];

    for (engine, stream, expected) in cases {
        let mut term = Terminal::new(80, 24, 100);
        term.feed(stream);
        let titles: Vec<String> = term
            .drain_osc_events()
            .into_iter()
            .filter_map(|e| match e {
                swarmoo_vt::OscEvent::Title(t) => Some(t),
                _ => None,
            })
            .collect();
        let detector = StateDetector::new(*engine);
        let got = detector.detect_from_terminal(&term, &titles);
        assert_eq!(got, *expected, "engine={engine:?}, screen={}", term.format_plain_active_screen());
    }
}

#[test]
fn hook_hint_updates_state_while_waiting_human_screen_guard_wins() {
    let mut detector = StateDetector::new(EngineKind::ClaudeCode);
    detector.observe_hook(BotState::Coding);
    let mut idle_term = Terminal::new(80, 24, 10);
    idle_term.feed(b"> ");
    assert_eq!(detector.detect_from_terminal(&idle_term, &[]), BotState::Coding);

    let mut blocked_term = Terminal::new(80, 24, 10);
    blocked_term.feed(b"Do you want to proceed? [y/n]");
    assert_eq!(
        detector.detect_from_terminal(&blocked_term, &[]),
        BotState::WaitingHuman
    );

    detector.clear_hook();
    assert_eq!(detector.detect_from_terminal(&idle_term, &[]), BotState::Idle);
}

#[test]
fn delivery_plan_guards_waiting_human_and_brackets_paste_with_300ms_enter() {
    assert_eq!(SUBMIT_DELAY, Duration::from_millis(300));
    assert_eq!(
        plan_injection(BotState::WaitingHuman, "run tests"),
        DeliveryPlan::DeferredWaitingHuman
    );
    assert_eq!(
        plan_injection(BotState::Idle, "hello\nworld"),
        DeliveryPlan::Ready {
            paste_bytes: b"\x1b[200~hello\nworld\x1b[201~".to_vec(),
            submit_delay: Duration::from_millis(300),
            submit_bytes: b"\r".to_vec(),
        }
    );
}

#[test]
fn codex_startup_help_banner_is_detected_as_idle_not_thinking() {
    let mut term = Terminal::new(100, 24, 100);
    term.feed(
        b">_ OpenAI Codex (v0.180.0)\r\n\
          /model - choose what model and reasoning effort to use\r\n\
          \xe2\x80\xba Ask Codex to do anything\r\n",
    );
    let detector = StateDetector::new(EngineKind::Codex);
    assert_eq!(detector.detect_from_terminal(&term, &[]), BotState::Idle);
}

#[test]
fn real_cli_screens_transition_cleanly_between_waiting_human_running_and_idle() {
    // 1. Codex 0.180.0 folder trust dialog must be WaitingHuman, NOT Idle.
    let mut codex_trust = Terminal::new(120, 36, 100);
    codex_trust.feed(
        "  Folder access\r\n  /tmp/proj\r\n  Trust this folder? Codex can read, edit, and run files here.\r\n\
         \u{203a} 1. Trust and continue\r\n  2. Back to Agent Command Center\r\n\
         enter continue \u{00b7} esc back \u{00b7} \u{2303}c quit\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::Codex).detect_from_terminal(&codex_trust, &[]),
        BotState::WaitingHuman
    );

    // 2. Claude after chat prompt containing `swarmoo msg` and returning to idle prompt -> Idle (not Communicating).
    let mut claude_idle = Terminal::new(120, 36, 100);
    claude_idle.feed(
        "\u{276f} [Swarmoo Chat #main from Human]: @all hello\r\n\
         (To reply in Project Chat, run: swarmoo msg \"<your reply>\")\r\n\
         \u{23fa} Done!\r\n\
         \u{276f}\r\n\
         Sonnet 5.6 medium\r\n\
         \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::ClaudeCode).detect_from_terminal(&claude_idle, &[]),
        BotState::Idle
    );

    // 3. Claude active bash approval dialog -> WaitingHuman.
    let mut claude_perm = Terminal::new(120, 36, 100);
    claude_perm.feed(
        "Auto mode couldn't check this action, so it needs your approval\r\n\
         Do you want to proceed?\r\n\
         \u{276f} No\r\n  Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::ClaudeCode).detect_from_terminal(&claude_perm, &[]),
        BotState::WaitingHuman
    );

    // 4. Codex idle after chat prompt containing `swarmoo msg` -> Idle (not Communicating).
    let mut codex_idle = Terminal::new(120, 36, 100);
    codex_idle.feed(
        "\u{203a} [Swarmoo Chat #main from Human]: @all hi\r\n\
         (To reply in Project Chat, run: swarmoo msg \"<your reply>\")\r\n\
         \u{25b8} Worked for 5s\r\n\
         \u{203a} Ask Codex to do anything\r\n\
         \u{2190} for agents \u{00b7} ? for shortcuts\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::Codex).detect_from_terminal(&codex_idle, &[]),
        BotState::Idle
    );

    // 5. Agy permission prompt -> WaitingHuman; running command -> Running; idle -> Idle.
    let agy_det = StateDetector::new(EngineKind::Agy);
    let mut agy_perm = Terminal::new(120, 36, 100);
    agy_perm.feed(
        "(To reply in Project Chat, run: swarmoo msg \"<your reply>\")\r\n\
         Requesting permission for:\r\n  echo hi\r\n\
         Run this command?\r\n> 1. Yes, run command\r\n\
         esc to cancel  accept-edits \u{00b7} \u{2691} 1 needs you\r\n"
            .as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_perm, &[]), BotState::WaitingHuman);

    let mut agy_run = Terminal::new(120, 36, 100);
    agy_run.feed(
        "(To reply in Project Chat, run: swarmoo msg \"<your reply>\")\r\n\
         \u{28ff} Running command...\r\n\
         esc to cancel   accept-edits\r\n"
            .as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_run, &[]), BotState::Running);

    let mut agy_idle = Terminal::new(120, 36, 100);
    agy_idle.feed(
        "(To reply in Project Chat, run: swarmoo msg \"<your reply>\")\r\n\
         > \r\n\
         ? for shortcuts   accept-edits\r\n"
            .as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_idle, &[]), BotState::Idle);

    // 6. Active running CLI whose command output prints `error:` must stay Running, not flip to Error.
    let mut claude_running_with_err = Terminal::new(120, 36, 100);
    claude_running_with_err.feed(
        "  swift test output: error: expected 1 got 2\r\n\
         \u{25cf} Zigzagging... (15s)\r\n\
         \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle) \u{00b7} esc to interrupt\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::ClaudeCode)
            .detect_from_terminal(&claude_running_with_err, &[]),
        BotState::Running
    );

    // 7. Codex MCP approval prompt (`enter to submit | esc to cancel`) -> WaitingHuman.
    let mut codex_mcp_perm = Terminal::new(120, 36, 100);
    codex_mcp_perm.feed(
        "\u{203a} 1. Allow   Run the tool and continue\r\n\
         enter to submit | esc to cancel\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::Codex).detect_from_terminal(&codex_mcp_perm, &[]),
        BotState::WaitingHuman
    );

    // 8. AGY global `⚑ 1 needs you` badge during active turn must NOT oscillate to WaitingHuman.
    let mut agy_badge_run = Terminal::new(120, 36, 100);
    agy_badge_run.feed(
        "Running command...\r\nesc to cancel   \u{2691} 1 needs you\r\n".as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_badge_run, &[]), BotState::Running);

    let mut agy_badge_idle = Terminal::new(120, 36, 100);
    agy_badge_idle.feed("? for shortcuts   \u{2691} 1 needs you\r\n".as_bytes());
    assert_eq!(agy_det.detect_from_terminal(&agy_badge_idle, &[]), BotState::Idle);

    // 9. Claude mid-turn PoW prose containing `All tests passed` with `esc to interrupt` stays Running.
    let mut claude_pow = Terminal::new(120, 36, 100);
    claude_pow.feed(
        "PoW summary: All tests passed.\r\nshift+tab to cycle \u{00b7} esc to interrupt\r\n"
            .as_bytes(),
    );
    assert_eq!(
        StateDetector::new(EngineKind::ClaudeCode).detect_from_terminal(&claude_pow, &[]),
        BotState::Running
    );

    // 10. PromptTracker suppresses numbered 4-option AGY modal collapse echoes while opening chained modal.
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition};
    let mut agy_modal = Terminal::new(120, 36, 100);
    agy_modal.feed(
        "Requesting permission for:\r\n  swarmoo bb get\r\n\
         \u{203a} 1. Yes, allow once\r\n  2. Yes, allow for session\r\n\
           3. Yes, and always allow for commands that start with 'swarmoo'\r\n\
           4. No\r\n\u{2191}/\u{2193} Navigate \u{00b7} Enter Confirm \u{00b7} Tab Amend\r\n"
            .as_bytes(),
    );
    let mut pt = PromptTracker::default();
    assert!(matches!(pt.observe(BotState::WaitingHuman, &agy_modal), PromptTransition::Opened { .. }));
    let _ = pt.begin_resolve(&agy_modal, "", true);
    // Partial teardown frame (subset header + collapsed options) -> NoChange.
    agy_modal.feed(
        "\x1b[2J\x1b[HRequesting permission for:\r\n  1. Yes, allow once\r\n  4. No\r\n".as_bytes(),
    );
    assert_eq!(pt.observe(BotState::WaitingHuman, &agy_modal), PromptTransition::NoChange);
    // Distinct chained modal -> Opened.
    agy_modal.feed(
        "\x1b[2J\x1b[HAllow access to this file?\r\n  /tmp/other\r\n\u{203a} 1. Yes\r\n  2. No\r\n"
            .as_bytes(),
    );
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &agy_modal),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("/tmp/other")
    ));

    // 11. plan_injection defers busy/sleeping states and permits Idle.
    for busy in [
        BotState::Thinking,
        BotState::Coding,
        BotState::Running,
        BotState::Reviewing,
        BotState::Communicating,
        BotState::Sleeping,
    ] {
        assert_eq!(plan_injection(busy, "ping"), DeliveryPlan::DeferredBusy, "state={busy:?}");
    }
    assert!(matches!(plan_injection(BotState::Idle, "ping"), DeliveryPlan::Ready { .. }));

    // 12. Stale hook clears automatically when an explicit manifest idle_prompt renders.
    let mut stale_det = StateDetector::new(EngineKind::Agy);
    stale_det.observe_hook(BotState::Coding);
    let mut non_idle = Terminal::new(80, 12, 50);
    non_idle.feed(b"plain output");
    assert!(!stale_det.clear_hook_if_idle_manifest(&non_idle, &[]));
    assert_eq!(stale_det.detect_from_terminal(&non_idle, &[]), BotState::Coding);
    let mut idle_term = Terminal::new(80, 12, 50);
    idle_term.feed(b"? for shortcuts\r\n");
    assert!(stale_det.clear_hook_if_idle_manifest(&idle_term, &[]));
    assert_eq!(stale_det.detect_from_terminal(&idle_term, &[]), BotState::Idle);
}

#[test]
fn agy_and_claude_gate_waiting_human_on_active_choice_chrome_and_ignore_stale_spinners() {
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition, selector_on_no};

    let agy_det = StateDetector::new(EngineKind::Agy);
    // 1. Stale `Requesting permission for:` in upper scrollback + active braille thinking spinner -> Thinking.
    let mut agy_stale = Terminal::new(120, 36, 100);
    agy_stale.feed(
        "Requesting permission for:\r\n  ls -la\r\n\
         \u{28ef} I am now examining the output...\r\n"
            .as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_stale, &[]), BotState::Thinking);

    // 2. Dismissal frame with braille `Running command...` + lingering footer -> Running.
    let mut agy_teardown = Terminal::new(120, 36, 100);
    agy_teardown.feed(
        "Requesting permission for:\r\n  swarmoo bb get\r\n\
         \u{28ef} Running command...\r\n\
         \u{2191}/\u{2193} Navigate \u{00b7} Tab Amend\r\n"
            .as_bytes(),
    );
    assert_eq!(agy_det.detect_from_terminal(&agy_teardown, &[]), BotState::Running);

    // 3. Claude mid-render auto-mode banner without interactive options -> NOT WaitingHuman,
    //    then transitions to WaitingHuman with selector_on_no == true once options render.
    let claude_det = StateDetector::new(EngineKind::ClaudeCode);
    let mut claude_partial = Terminal::new(120, 36, 100);
    claude_partial.feed(
        "Auto mode couldn't check this action, so it needs your approval\r\n\
         Do you want to proceed?\r\n"
            .as_bytes(),
    );
    assert_ne!(
        claude_det.detect_from_terminal(&claude_partial, &[]),
        BotState::WaitingHuman
    );
    claude_partial.feed(
        "\u{276f} No\r\n  Yes\r\ntab to amend \u{00b7} esc to cancel\r\n".as_bytes(),
    );
    assert_eq!(
        claude_det.detect_from_terminal(&claude_partial, &[]),
        BotState::WaitingHuman
    );
    assert!(selector_on_no(&claude_partial.format_plain_active_screen()));

    // 4. PromptTracker Resolving suppresses scrollback shifts, timer ticks, and selector flips,
    //    while opening a genuinely distinct chained modal with active choices.
    let mut term = Terminal::new(120, 36, 100);
    term.feed(
        "prior output line 0\r\n\
         Auto mode couldn't check this action\r\n\
         Do you want to proceed? (0s)\r\n\
         \u{276f} No\r\n  Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    let mut pt = PromptTracker::default();
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { .. }
    ));
    let bytes = pt.begin_resolve(&term, "", true);
    assert_eq!(bytes, b"\x1b[B\r");

    // 3 scrollback lines shift in above the modal, timer advances, selector flips to Yes -> NoChange.
    term.feed(
        "\x1b[2J\x1b[H\
         shifted scrollback 1\r\n\
         shifted scrollback 2\r\n\
         shifted scrollback 3\r\n\
         Auto mode couldn't check this action\r\n\
         Do you want to proceed? (4s)\r\n\
           No\r\n\u{276f} Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    assert_eq!(pt.observe(BotState::WaitingHuman, &term), PromptTransition::NoChange);

    // Spinner/footer-only teardown frame without choice chrome -> NoChange.
    term.feed(
        "\x1b[2J\x1b[H\
         different upper line\r\n\
         \u{28ef} Running command...\r\n"
            .as_bytes(),
    );
    assert_eq!(pt.observe(BotState::WaitingHuman, &term), PromptTransition::NoChange);

    // Distinct chained modal with active choice chrome -> Opened.
    term.feed(
        "\x1b[2J\x1b[H\
         Allow access to this file?\r\n\
         /tmp/chained.txt\r\n\
         \u{203a} 1. Yes\r\n  2. No\r\n"
            .as_bytes(),
    );
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("/tmp/chained.txt")
    ));
}

#[test]
fn claude_active_spinner_overrides_lingering_footer_and_anchor_guards_short_substrings() {
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition, modal_anchor};

    let claude_det = StateDetector::new(EngineKind::ClaudeCode);
    let mut claude_teardown = Terminal::new(120, 36, 100);
    claude_teardown.feed(
        "\u{2733} Ebbing\u{2026} (4s \u{00b7} \u{2193} 236 tokens)\r\n\
           \u{23bf} Tip: use /help\r\n\
           Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    assert_eq!(
        claude_det.detect_from_terminal(&claude_teardown, &["\u{280b} Ebbing".into()]),
        BotState::Thinking
    );
    assert_ne!(
        claude_det.detect_from_terminal(&claude_teardown, &[]),
        BotState::WaitingHuman
    );

    // `⎿ Tip:` must be dropped from modal_anchor.
    assert!(
        modal_anchor("Do you want to proceed?\n\u{23bf} Tip: use /help")
            .iter()
            .all(|l| !l.contains("tip:"))
    );

    // Short (<6 char) anchor line `ls` must NOT suppress a distinct chained modal `ls -la /etc`.
    let mut term = Terminal::new(80, 12, 50);
    term.feed(b"ls\r\n\xe2\x9d\xaf No\r\n  Yes\r\n");
    let mut pt = PromptTracker::default();
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { .. }
    ));
    let _ = pt.begin_resolve(&term, "", true);
    term.feed(b"\x1b[2J\x1b[HAllow command?\r\nls -la /etc\r\n\xe2\x9d\xaf No\r\n  Yes\r\n");
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("ls -la /etc")
    ));
}

#[test]
fn claude_middle_dot_spinner_overrides_lingering_footer_and_resolve_flicker_cooldown_works() {
    use std::time::{Duration, Instant};
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition};

    // 1. Claude middle-dot (`· Flowing… (2s · ↓ 311 tokens)`) overrides lingering `tab to amend · esc to cancel`.
    let claude_det = StateDetector::new(EngineKind::ClaudeCode);
    let mut dot_spinner = Terminal::new(120, 36, 100);
    dot_spinner.feed(
        "\u{00b7} Flowing\u{2026} (2s \u{00b7} \u{2193} 311 tokens)\r\n\
           Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    assert_ne!(
        claude_det.detect_from_terminal(&dot_spinner, &[]),
        BotState::WaitingHuman
    );
    assert_eq!(
        claude_det.detect_from_terminal(&dot_spinner, &["\u{280b} Flowing".into()]),
        BotState::Thinking
    );

    // Active modal containing mid-line `·` in footer still detects WaitingHuman.
    let mut active_modal = Terminal::new(120, 36, 100);
    active_modal.feed(
        "Do you want to proceed?\r\n\
         \u{276f} No\r\n  Yes\r\n\
         tab to amend \u{00b7} esc to cancel\r\n"
            .as_bytes(),
    );
    assert_eq!(
        claude_det.detect_from_terminal(&active_modal, &[]),
        BotState::WaitingHuman
    );

    // 2. Deterministic observe_at cooldown suppresses 1-frame Running -> WaitingHuman flicker
    //    while opening distinct chained modals immediately and repeat modals after cooldown.
    let t0 = Instant::now();
    let mut term = Terminal::new(120, 36, 100);
    term.feed(
        "Requesting permission for:\r\n  swarmoo task list\r\n\
         > 1. Yes, run command\r\n  2. No\r\n"
            .as_bytes(),
    );
    let mut pt = PromptTracker::default();
    assert!(matches!(
        pt.observe_at(BotState::WaitingHuman, &term, t0),
        PromptTransition::Opened { .. }
    ));
    let _ = pt.begin_resolve(&term, "", true);
    assert_eq!(
        pt.observe_at(BotState::Running, &term, t0),
        PromptTransition::Cleared
    );
    // Same resolved modal flickers back within cooldown -> suppressed.
    assert_eq!(
        pt.observe_at(BotState::WaitingHuman, &term, t0 + Duration::from_millis(100)),
        PromptTransition::NoChange
    );
    // Genuine distinct chained modal during cooldown -> Opened immediately.
    let mut modal_b = Terminal::new(120, 36, 100);
    modal_b.feed(
        "Allow access to this file?\r\n  /tmp/secret_note.md\r\n\
         > 1. Yes\r\n  2. No\r\n"
            .as_bytes(),
    );
    assert!(matches!(
        pt.observe_at(BotState::WaitingHuman, &modal_b, t0 + Duration::from_millis(150)),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("/tmp/secret_note.md")
    ));

    // Separate cooldown run: same modal appearing after cooldown (t0 + 3s) -> Opened.
    let mut pt2 = PromptTracker::default();
    assert!(matches!(
        pt2.observe_at(BotState::WaitingHuman, &term, t0),
        PromptTransition::Opened { .. }
    ));
    let _ = pt2.begin_resolve(&term, "", true);
    assert_eq!(
        pt2.observe_at(BotState::Running, &term, t0),
        PromptTransition::Cleared
    );
    assert!(matches!(
        pt2.observe_at(BotState::WaitingHuman, &term, t0 + Duration::from_secs(3)),
        PromptTransition::Opened { .. }
    ));
}

#[test]
fn agy_header_collapse_teardown_suppresses_scrollback_fallback_while_real_chained_modal_opens() {
    use swarmoo_cli_adapter::{PromptTracker, PromptTransition};

    let mut term = Terminal::new(120, 36, 100);
    term.feed(
        "I finished checking files.\r\n\
         Now preparing verification.\r\n\
         Requesting permission for:\r\n  ls -la project-9\r\n\
         > 1. Yes, allow once\r\n  2. Yes, and always allow 'ls'\r\n  3. No\r\n"
            .as_bytes(),
    );
    let mut pt = PromptTracker::default();
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { .. }
    ));
    let _ = pt.begin_resolve(&term, "", true);

    // Header collapses into `● Ran 11 commands` above ordinary scrollback while numbered options linger.
    term.feed(
        "\x1b[2J\x1b[H\
         I finished checking files.\r\n\
         Now preparing verification.\r\n\
         \u{25cf} Ran 11 commands\r\n\
         > 1. Yes, allow once\r\n  2. Yes, and always allow 'ls'\r\n  3. No\r\n"
            .as_bytes(),
    );
    assert_eq!(pt.observe(BotState::WaitingHuman, &term), PromptTransition::NoChange);

    // Distinct chained modal with real prompt header opens immediately.
    term.feed(
        "\x1b[2J\x1b[H\
         Allow access to this file?\r\n  /tmp/other\r\n\
         \u{203a} 1. Yes\r\n  2. No\r\n"
            .as_bytes(),
    );
    assert!(matches!(
        pt.observe(BotState::WaitingHuman, &term),
        PromptTransition::Opened { screen_tail } if screen_tail.contains("/tmp/other")
    ));
}
