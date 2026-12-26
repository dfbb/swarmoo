use std::time::Duration;

use swarmoo_cli_adapter::{
    DeliveryPlan, SUBMIT_DELAY, StateDetector, inject_with_sleep, load_embedded_manifest,
    plan_injection,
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
fn delivery_controller_guards_waiting_human_and_delays_enter_by_300ms() {
    assert_eq!(SUBMIT_DELAY, Duration::from_millis(300));
    assert_eq!(
        plan_injection(BotState::WaitingHuman, "run tests"),
        DeliveryPlan::DeferredWaitingHuman
    );

    let mut events = Vec::new();
    let mut slept = Vec::new();
    let injected = inject_with_sleep(
        BotState::Idle,
        "hello\nworld",
        |bytes| {
            events.push(bytes.to_vec());
            Ok(())
        },
        |dur| slept.push(dur),
    )
    .unwrap();

    assert!(injected);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], b"\x1b[200~hello\nworld\x1b[201~");
    assert_eq!(events[1], b"\r");
    assert_eq!(slept, vec![Duration::from_millis(300)]);

    let mut blocked_events = Vec::new();
    let deferred = inject_with_sleep(
        BotState::WaitingHuman,
        "do not type",
        |b| {
            blocked_events.push(b.to_vec());
            Ok(())
        },
        |_| {},
    )
    .unwrap();
    assert!(!deferred);
    assert!(blocked_events.is_empty());
}
