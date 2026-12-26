use swarmoo_core::{BotState, JrpgTheme, Locale, i18n, redact_secrets};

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
