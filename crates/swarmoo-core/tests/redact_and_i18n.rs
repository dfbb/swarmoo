use swarmoo_core::{
    AuditLayer, BotState, HandoffKind, JrpgTheme, Locale, MilestoneExecutionMode, MilestoneStatus,
    OrchestrationRunStatus, OrchestrationStrategy, SwarmBusKind, WorkerRunRole,
    contains_unredacted_secret, i18n, redact_host_paths, redact_secrets,
};

#[test]
fn redact_secrets_scrubs_keys_tokens_passwords_and_emails() {
    let sample = concat!(
        "openai=sk-abcdefghijklmnopqrstuv ",
        "gh=ghp_1234567890abcdefghij1234 ",
        "aws=AKIAIOSFODNN7EXAMPLE ",
        "slack=xoxb-1234567890-abcdef ",
        "hdr=\"Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\" ",
        "basic=\"Authorization: Basic dXNlcjpwYXNz\" ",
        "url=postgres://app:hunter2@localhost:5432/app ",
        "DB_PASS=supersecret ",
        "MYSQL_PWD=hunter2 ",
        r#"json={"password": "my secret pwd", "api_key": "abc-xyz"} "#,
        "mail=alice.smith@example.com"
    );

    let out = redact_secrets(sample);
    for leaked in [
        "sk-abcdefghijklmnopqrstuv",
        "ghp_1234567890abcdefghij1234",
        "AKIAIOSFODNN7EXAMPLE",
        "xoxb-1234567890-abcdef",
        "eyJhbGciOiJIUzI1NiJ9",
        "dXNlcjpwYXNz",
        "hunter2",
        "supersecret",
        "my secret pwd",
        "abc-xyz",
        "alice.smith@example.com",
    ] {
        assert!(!out.contains(leaked), "leaked `{leaked}` in: {out}");
    }
    assert!(out.contains("postgres://app:[redacted]@localhost:5432/app"));
    assert!(out.contains("[redacted]"));
}

#[test]
fn redact_secrets_preserves_normal_text_versions_assets_and_git_remotes() {
    let clean = "upgrade react@18.3.1, keep logo@2x.png, remote git@github.com:org/repo.git, \
                 unit wg-quick@wg0.service, risk-free primary_key bypass path src/components/dashboard/Chart.tsx";
    assert_eq!(redact_secrets(clean), clean);
}

#[test]
fn i18n_switches_en_zh_labels_and_exposes_localized_nickname_pools() {
    assert_eq!(i18n::t(Locale::En, "nav.inbox"), "Inbox");
    assert_eq!(i18n::t(Locale::Zh, "nav.inbox"), "收件箱");
    assert_eq!(i18n::t(Locale::En, "nav.projects"), "Projects");
    assert_eq!(i18n::t(Locale::Zh, "nav.projects"), "项目");
    assert_eq!(i18n::t(Locale::En, "action.approve"), "Approve");
    assert_eq!(i18n::t(Locale::Zh, "action.approve"), "批准");

    assert_eq!(
        i18n::theme_label(Locale::Zh, JrpgTheme::HeroesDemonLord),
        "勇者打魔王"
    );
    assert_eq!(
        i18n::theme_label(Locale::Zh, JrpgTheme::Office),
        "办公室模拟"
    );
    assert_eq!(
        i18n::theme_label(Locale::Zh, JrpgTheme::Classroom),
        "上课教室"
    );
    assert_ne!(
        i18n::theme_label(Locale::En, JrpgTheme::HeroesDemonLord),
        i18n::theme_label(Locale::Zh, JrpgTheme::HeroesDemonLord)
    );

    for state in [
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
    ] {
        assert!(!i18n::bot_state_label(Locale::En, state).is_empty());
        assert!(!i18n::bot_state_label(Locale::Zh, state).is_empty());
    }

    let zh_names = i18n::nickname_pool(Locale::Zh);
    for expected in ["大超", "小美", "阿狗"] {
        assert!(zh_names.contains(&expected), "missing zh nickname {expected}");
    }
    let en_names = i18n::nickname_pool(Locale::En);
    for expected in ["Bob", "Alice", "Allen"] {
        assert!(en_names.contains(&expected), "missing en nickname {expected}");
    }
}

#[test]
fn redact_secrets_exempts_lowercase_git_sha1_and_sha256_only() {
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let line = format!("base={sha1} truth={sha256}");
    assert_eq!(redact_secrets(&line), line);
    assert!(!contains_unredacted_secret(&line));

    // Uppercase hex, wrong length, or explicit secret assignment stay redacted.
    let upper_sha1 = sha1.to_ascii_uppercase();
    assert_eq!(redact_secrets(&upper_sha1), "[redacted]");
    let len_41 = format!("{sha1}0");
    assert_eq!(redact_secrets(&len_41), "[redacted]");
    let len_63 = &sha256[..63];
    assert_eq!(redact_secrets(len_63), "[redacted]");
    let assigned = format!("token={sha1}");
    assert_eq!(redact_secrets(&assigned), "[redacted]");
    assert!(contains_unredacted_secret(&assigned));
}

#[test]
fn contains_unredacted_secret_detects_secrets_and_ignores_clean_text() {
    assert!(!contains_unredacted_secret(
        "Implement handoff validation with sha 0123456789abcdef0123456789abcdef01234567"
    ));
    assert!(contains_unredacted_secret(
        "Use api key sk-abcdefghijklmnopqrstuv in prod"
    ));
    assert!(contains_unredacted_secret("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.a.b"));
}

#[test]
fn redact_host_paths_scrubs_macos_linux_and_windows_home_dirs() {
    let prose = "Checked /Users/alice/Sites/app/src/lib.rs, /home/bob/work/repo, \
                 and C:\\Users\\carol\\proj\\main.rs plus /Users/dave";
    let scrubbed = redact_host_paths(prose);
    assert_eq!(
        scrubbed,
        "Checked <home>/Sites/app/src/lib.rs, <home>/work/repo, \
         and <home>\\proj\\main.rs plus <home>"
    );
    assert!(!scrubbed.contains("alice"));
    assert!(!scrubbed.contains("bob"));
    assert!(!scrubbed.contains("carol"));
    assert!(!scrubbed.contains("dave"));
}

#[test]
fn i18n_covers_new_worker_roles_and_orchestration_labels_and_keys() {
    for role in [
        WorkerRunRole::Implementer,
        WorkerRunRole::SpecialistReviewer,
        WorkerRunRole::FinalReviewer,
        WorkerRunRole::RaceCandidateA,
        WorkerRunRole::RaceCandidateB,
        WorkerRunRole::Planner,
        WorkerRunRole::Challenger,
        WorkerRunRole::SpecAuditor,
        WorkerRunRole::AdversarialAuditor,
        WorkerRunRole::HandoffDistiller,
    ] {
        let en = i18n::worker_run_role_label(Locale::En, role);
        let zh = i18n::worker_run_role_label(Locale::Zh, role);
        assert!(!en.is_empty());
        assert!(!zh.is_empty());
        assert_ne!(en, zh, "expected distinct EN/ZH labels for {role:?}");
    }

    for strategy in [
        OrchestrationStrategy::Boost,
        OrchestrationStrategy::Swarm,
        OrchestrationStrategy::Teamwork,
    ] {
        assert!(!i18n::orchestration_strategy_label(Locale::En, strategy).is_empty());
        assert!(!i18n::orchestration_strategy_label(Locale::Zh, strategy).is_empty());
    }
    for status in [
        OrchestrationRunStatus::Planning,
        OrchestrationRunStatus::AwaitingPlanApproval,
        OrchestrationRunStatus::Running,
        OrchestrationRunStatus::Rotating,
        OrchestrationRunStatus::Auditing,
        OrchestrationRunStatus::Paused,
        OrchestrationRunStatus::StoppedByLimit,
        OrchestrationRunStatus::Escalated,
        OrchestrationRunStatus::Completed,
        OrchestrationRunStatus::Cancelled,
    ] {
        assert!(!i18n::orchestration_run_status_label(Locale::En, status).is_empty());
        assert!(!i18n::orchestration_run_status_label(Locale::Zh, status).is_empty());
    }
    for status in [
        MilestoneStatus::Blocked,
        MilestoneStatus::Pending,
        MilestoneStatus::Running,
        MilestoneStatus::Auditing,
        MilestoneStatus::BlockedByAudit,
        MilestoneStatus::Completed,
        MilestoneStatus::Escalated,
        MilestoneStatus::Cancelled,
    ] {
        assert!(!i18n::milestone_status_label(Locale::En, status).is_empty());
        assert!(!i18n::milestone_status_label(Locale::Zh, status).is_empty());
    }
    for mode in [
        MilestoneExecutionMode::SingleWorker,
        MilestoneExecutionMode::Boost,
        MilestoneExecutionMode::Swarm,
    ] {
        assert!(!i18n::milestone_execution_mode_label(Locale::En, mode).is_empty());
        assert!(!i18n::milestone_execution_mode_label(Locale::Zh, mode).is_empty());
    }
    for layer in [
        AuditLayer::DeterministicRatchet,
        AuditLayer::SpecConformance,
        AuditLayer::AdversarialAudit,
        AuditLayer::Challenge,
    ] {
        assert!(!i18n::audit_layer_label(Locale::En, layer).is_empty());
        assert!(!i18n::audit_layer_label(Locale::Zh, layer).is_empty());
    }
    for kind in [
        HandoffKind::GenerationRotation,
        HandoffKind::MilestoneCheckpoint,
        HandoffKind::Failover,
    ] {
        assert!(!i18n::handoff_kind_label(Locale::En, kind).is_empty());
        assert!(!i18n::handoff_kind_label(Locale::Zh, kind).is_empty());
    }
    for kind in [
        SwarmBusKind::Assign,
        SwarmBusKind::Progress,
        SwarmBusKind::Done,
        SwarmBusKind::Challenge,
        SwarmBusKind::Handover,
        SwarmBusKind::StallAlert,
        SwarmBusKind::Escalation,
    ] {
        assert!(!i18n::swarm_bus_kind_label(Locale::En, kind).is_empty());
        assert!(!i18n::swarm_bus_kind_label(Locale::Zh, kind).is_empty());
    }

    for key in [
        "kanban.runs",
        "orch.new_run",
        "orch.goal_badge",
        "orch.pause",
        "orch.resume",
        "orch.rotate",
        "orch.cancel",
        "orch.accept_finding",
        "orch.drop_finding",
        "orch.tab.overview",
        "orch.tab.milestones",
        "orch.tab.handoffs",
        "orch.tab.bus",
        "orch.tab.workers",
        "orch.handoff.truth_layer",
        "orch.handoff.distilled_layer",
        "orch.handoff.degraded",
        "orch.handoff.succeeded",
        "orch.bus.post",
        "orch.bus.ack",
        "inbox.plan_approval",
        "inbox.proposed_ratchet_approval",
        "inbox.orchestration_escalation",
        "inbox.orchestration_deliverable",
        "inbox.landing_fallback_notice",
        "tui.runs_tab",
        "tui.read_only_hint",
    ] {
        assert!(!i18n::t(Locale::En, key).is_empty(), "missing EN key {key}");
        assert!(!i18n::t(Locale::Zh, key).is_empty(), "missing ZH key {key}");
    }
}
