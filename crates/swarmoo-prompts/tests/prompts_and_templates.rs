use std::path::PathBuf;

use swarmoo_core::SwarmooPaths;
use swarmoo_prompts::{BUILTIN_ROLES, PromptRegistry};
use tempfile::TempDir;

fn test_paths() -> (TempDir, SwarmooPaths) {
    let dir = TempDir::new().expect("tempdir");
    let paths = SwarmooPaths::from_home(dir.path());
    paths.ensure_dirs().expect("ensure dirs");
    (dir, paths)
}

#[test]
fn embedded_prompts_cover_all_six_roles_with_poteto_method_and_reset() {
    let (_dir, paths) = test_paths();
    let registry = PromptRegistry::new(paths.clone());

    let listed = registry.list().expect("list built-in prompts");
    let roles: Vec<&str> = listed.iter().map(|r| r.role.as_str()).collect();
    assert_eq!(roles, BUILTIN_ROLES);
    assert_eq!(roles.len(), 6);

    for rec in &listed {
        assert!(!rec.is_override, "role {} should default to built-in", rec.role);
        assert_eq!(rec.frontmatter["role"], rec.role);
        assert_eq!(rec.frontmatter["method"], "poteto-method");
        let lower = rec.content.to_lowercase();
        assert!(
            lower.contains("restate") && lower.contains("boundar"),
            "role {} missing step 1 (align/restate before acting)",
            rec.role
        );
        assert!(
            lower.contains("high-bar") && lower.contains("micromanag"),
            "role {} missing step 2 (high-bar goal without micromanagement)",
            rec.role
        );
        assert!(
            lower.contains("proof-of-work") && lower.contains("try to break it"),
            "role {} missing step 3 (PoW + adversarial verification)",
            rec.role
        );
        assert!(
            lower.contains("deterministic") && lower.contains("workspace.yaml"),
            "role {} missing step 4 (distill repeated rules into deterministic gates)",
            rec.role
        );
    }

    let reviewer = registry.get("reviewer").expect("get reviewer");
    assert_eq!(reviewer.frontmatter["read_only"], true);
    let compactor = registry.get("memory_compactor").expect("get memory_compactor");
    assert_eq!(compactor.frontmatter["read_only"], true);

    let custom_worker = "---\nrole: worker\nmethod: poteto-method\ncustom: true\n---\n\n# Custom Worker\n";
    let saved = registry
        .save_override("worker", custom_worker)
        .expect("save override");
    assert!(saved.is_override);
    assert_eq!(saved.content, custom_worker);
    assert_eq!(saved.frontmatter["custom"], true);
    let override_path: PathBuf = paths.prompts_dir().join("worker.md");
    assert!(override_path.exists());

    let fetched = registry.get("Worker").expect("get overridden worker");
    assert!(fetched.is_override);
    assert_eq!(fetched.content, custom_worker);

    let reset = registry.reset("worker").expect("reset worker");
    assert!(!reset.is_override);
    assert!(!override_path.exists());
    assert!(reset.content.contains("# Worker Bot"));
}

#[test]
fn save_override_rejects_invalid_role_and_malformed_frontmatter() {
    let (_dir, paths) = test_paths();
    let registry = PromptRegistry::new(paths);

    assert!(registry.save_override("../evil", "---\nrole: worker\n---\nbody").is_err());
    assert!(registry.save_override("unknown_role", "---\nrole: unknown\n---\nbody").is_err());
    assert!(registry.save_override("worker", "# Missing frontmatter").is_err());
    assert!(registry.save_override("worker", "---\n- not-a-mapping\n---\nbody").is_err());
}

#[test]
fn prompts_zip_export_import_creates_mandatory_snapshot_and_rolls_back_exactly() {
    let (dir, paths) = test_paths();
    let registry = PromptRegistry::new(paths.clone());

    let orig_admin = "---\nrole: admin\nmethod: poteto-method\nrev: 1\n---\n\n# Original Admin\n";
    registry.save_override("admin", orig_admin).expect("save orig admin");

    let export_path = dir.path().join("exports").join("prompts.zip");
    registry.export_zip(&export_path).expect("export zip");
    assert!(export_path.exists());

    // Build an incoming archive with overwritten admin and worker prompts.
    let incoming_zip = dir.path().join("incoming.zip");
    {
        use std::io::Write;
        let file = std::fs::File::create(&incoming_zip).expect("create incoming zip");
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        writer.start_file("admin.md", opts).expect("start admin");
        writer
            .write_all(b"---\nrole: admin\nrev: 2\n---\n\n# Overwritten Admin\n")
            .expect("write admin");
        writer.start_file("worker.md", opts).expect("start worker");
        writer
            .write_all(b"---\nrole: worker\nrev: 2\n---\n\n# Overwritten Worker\n")
            .expect("write worker");
        writer.finish().expect("finish zip");
    }

    let backup_path = registry.import_zip(&incoming_zip).expect("import zip");
    assert!(backup_path.exists());
    assert_eq!(backup_path.parent(), Some(paths.backups_dir().as_path()));
    let backup_name = backup_path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("backup filename")
        .to_string();
    assert!(backup_name.starts_with("prompts-") && backup_name.ends_with(".zip"));

    // Verify backup archive actually captured prior prompt content.
    {
        use std::io::Read;
        let file = std::fs::File::open(&backup_path).expect("open backup");
        let mut archive = zip::ZipArchive::new(file).expect("read backup zip");
        let mut saved_admin = String::new();
        archive
            .by_name("admin.md")
            .expect("admin.md in backup")
            .read_to_string(&mut saved_admin)
            .expect("read backup admin");
        assert_eq!(saved_admin, orig_admin);
    }

    // Verify active prompts are overwritten.
    assert!(registry.get("admin").unwrap().content.contains("# Overwritten Admin"));
    assert!(registry.get("worker").unwrap().is_override);
    assert!(registry.get("worker").unwrap().content.contains("# Overwritten Worker"));

    // Second import produces a second distinct backup snapshot.
    let backup_path_2 = registry.import_zip(&export_path).expect("second import");
    assert_ne!(backup_path, backup_path_2);
    assert_eq!(registry.list_backups().expect("list backups").len(), 2);

    // Rollback to first backup restores exact pre-import override state and content.
    let restored = registry.rollback(&backup_name).expect("rollback");
    let admin = restored.iter().find(|r| r.role == "admin").unwrap();
    let worker = restored.iter().find(|r| r.role == "worker").unwrap();
    assert!(admin.is_override);
    assert_eq!(admin.content, orig_admin);
    assert!(!worker.is_override);
    assert!(worker.content.contains("# Worker Bot"));
    assert!(!paths.prompts_dir().join("worker.md").exists());

    // Reject path traversal in rollback backup name.
    assert!(registry.rollback("../evil.zip").is_err());
}

#[test]
fn prompts_zip_import_rejects_zip_slip_without_overwriting_active_prompts() {
    let (dir, paths) = test_paths();
    let registry = PromptRegistry::new(paths.clone());

    let malicious = dir.path().join("malicious.zip");
    {
        use std::io::Write;
        let file = std::fs::File::create(&malicious).expect("create malicious zip");
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        writer.start_file("../escape.md", opts).expect("start evil");
        writer.write_all(b"---\nrole: admin\n---\nevil").expect("write evil");
        writer.finish().expect("finish malicious");
    }

    assert!(registry.import_zip(&malicious).is_err());
    assert!(registry.list_backups().unwrap().is_empty());
    assert!(!registry.get("admin").unwrap().is_override);
}

fn valid_template_source() -> swarmoo_prompts::ProjectExportSource {
    use std::collections::BTreeMap;
    use swarmoo_core::{
        BotRole, EngineKind, JrpgTheme, ModelSlot, ModelTieringConfig, SafetyMode,
    };
    use swarmoo_prompts::{ProjectExportSource, TemplateBotExport, WorkspaceTemplate};

    let mut custom_prompts = BTreeMap::new();
    custom_prompts.insert(
        "worker".to_string(),
        "---\nrole: worker\nmethod: poteto-method\n---\n\n# Repo Worker\n".to_string(),
    );
    let mut blackboard_keys = BTreeMap::new();
    blackboard_keys.insert(
        "project:conventions".to_string(),
        serde_json::json!({ "spec_path": "docs/SPEC.md", "default_branch": "main" }),
    );
    ProjectExportSource {
        name: "starter-swarm".to_string(),
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::HeroesDemonLord,
        model_tiering: ModelTieringConfig::default(),
        bots: vec![TemplateBotExport {
            role: BotRole::Admin,
            engine: EngineKind::ClaudeCode,
            model_slot: ModelSlot::Planner,
            safety_mode: Some(SafetyMode::Tiered),
            account_profile: Some("personal-alice-claude".to_string()),
            mcp_enabled: true,
            bare_profile: false,
            nickname: Some("Lead".to_string()),
            avatar_id: Some("hero_01".to_string()),
        }],
        custom_prompts,
        blackboard_keys,
        workspace: WorkspaceTemplate {
            env_files: vec![".env.local".to_string()],
            readonly_mounts: vec!["config/dev.json".to_string()],
            cache_links: vec!["target".to_string()],
            write_allowlist: vec!["src/**".to_string(), "tests/**".to_string()],
        },
        extra_files: BTreeMap::new(),
    }
}

#[test]
fn project_template_export_strips_account_profile_and_imports_bound_to_repo_path() {
    use std::io::Read;
    use swarmoo_core::{JrpgTheme, SafetyMode};
    use swarmoo_prompts::{export_project_template, import_project_template};

    let dir = TempDir::new().expect("tempdir");
    let archive_path = dir.path().join("starter.template.zip");
    let source = valid_template_source();

    export_project_template(&source, &archive_path).expect("export valid template");
    assert!(archive_path.exists());

    // Verify archive contents and ensure account_profile was stripped.
    let file = std::fs::File::open(&archive_path).expect("open archive");
    let mut zip = zip::ZipArchive::new(file).expect("read archive");
    let mut combined = String::new();
    let mut names = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("entry");
        let name = entry.name().expect("entry name").into_owned();
        names.push(name);
        entry.read_to_string(&mut combined).expect("read entry");
    }
    assert!(names.contains(&"template.yaml".to_string()));
    assert!(names.contains(&"workspace.yaml".to_string()));
    assert!(names.contains(&"prompts/worker.md".to_string()));
    assert!(!combined.contains("personal-alice-claude"));
    assert!(!combined.contains("account_profile"));

    // Import hydrates a new ProjectSpec bound to caller's repo path.
    let repo_path = dir.path().join("my-new-repo");
    let imported = import_project_template(&archive_path, &repo_path).expect("import template");
    assert_eq!(imported.project.name, "starter-swarm");
    assert_eq!(imported.project.primary_repo_path, repo_path);
    assert_eq!(imported.project.safety_mode, SafetyMode::Tiered);
    assert_eq!(imported.project.jrpg_theme, JrpgTheme::HeroesDemonLord);
    assert_eq!(imported.bots.len(), 1);
    assert_eq!(imported.workspace.env_files, vec![".env.local".to_string()]);
    assert!(imported.custom_prompts.contains_key("worker"));
    assert!(imported.blackboard_keys.contains_key("project:conventions"));
    assert_eq!(
        imported.project.config_json.as_ref().unwrap()["model_tiering"]["automation_summarizer"]
            ["allow_flagship"],
        false
    );
}

#[test]
fn project_template_sanitization_rejects_every_forbidden_artifact_with_zero_leakage() {
    use swarmoo_prompts::{PromptError, export_project_template};

    let dir = TempDir::new().expect("tempdir");
    let cases: Vec<(&str, Box<dyn FnOnce(&mut swarmoo_prompts::ProjectExportSource)>)> = vec![
        (
            "unix_users_path",
            Box::new(|s| {
                s.blackboard_keys.insert(
                    "bad".into(),
                    serde_json::json!("/Users/alice/secret/repo"),
                );
            }),
        ),
        (
            "linux_home_path",
            Box::new(|s| {
                s.workspace.readonly_mounts.push("/home/bob/.ssh/config".into());
            }),
        ),
        (
            "windows_abs_path",
            Box::new(|s| {
                s.custom_prompts.insert(
                    "admin".into(),
                    "---\nrole: admin\n---\nsee C:\\Users\\bob\\keys\n".into(),
                );
            }),
        ),
        (
            "dotenv_file",
            Box::new(|s| {
                s.extra_files
                    .insert(".env.production".into(), "FOO=bar\n".into());
            }),
        ),
        (
            "secret_api_key",
            Box::new(|s| {
                s.custom_prompts.insert(
                    "planner".into(),
                    "---\nrole: planner\n---\nuse sk-abc1234567890defghijklmnop\n".into(),
                );
            }),
        ),
        (
            "pem_private_key",
            Box::new(|s| {
                s.extra_files.insert(
                    "notes.md".into(),
                    "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n".into(),
                );
            }),
        ),
        (
            "chat_transcript_file",
            Box::new(|s| {
                s.extra_files
                    .insert("chat_transcript.json".into(), "[]".into());
            }),
        ),
        (
            "chat_history_key",
            Box::new(|s| {
                s.blackboard_keys
                    .insert("chat_messages".into(), serde_json::json!([{"content": "hi"}]));
            }),
        ),
        (
            "account_identifier_key",
            Box::new(|s| {
                s.blackboard_keys
                    .insert("account_id".into(), serde_json::json!("acct-999"));
            }),
        ),
        (
            "email_identifier",
            Box::new(|s| {
                s.blackboard_keys
                    .insert("owner".into(), serde_json::json!("alice@company.com"));
            }),
        ),
    ];

    for (label, mutate) in cases {
        let mut src = valid_template_source();
        mutate(&mut src);
        let dest = dir.path().join(format!("{label}.zip"));
        let err = export_project_template(&src, &dest)
            .expect_err(&format!("case {label} should be rejected"));
        assert!(
            matches!(err, PromptError::SanitizationFailed(_)),
            "case {label} returned unexpected error: {err:?}"
        );
        assert!(!dest.exists(), "case {label} must not write archive on rejection");
    }
}

#[test]
fn project_template_import_rejects_tampered_archive_containing_secrets_or_paths() {
    use std::io::Write;
    use swarmoo_prompts::{PromptError, export_project_template, import_project_template};

    let dir = TempDir::new().expect("tempdir");
    let clean_path = dir.path().join("clean.zip");
    export_project_template(&valid_template_source(), &clean_path).expect("export clean");

    let tampered = dir.path().join("tampered.zip");
    {
        let file = std::fs::File::create(&tampered).expect("create tampered");
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        writer.start_file("template.yaml", opts).unwrap();
        writer
            .write_all(b"version: 1\nname: bad\nsafety_mode: tiered\njrpg_theme: office\n")
            .unwrap();
        writer.start_file(".env", opts).unwrap();
        writer.write_all(b"API_KEY=secret123456\n").unwrap();
        writer.finish().unwrap();
    }

    let err = import_project_template(&tampered, &dir.path().join("repo"))
        .expect_err("tampered archive must fail sanitization");
    assert!(matches!(err, PromptError::SanitizationFailed(_)));
}

#[test]
fn orchestration_prompts_encode_swarm_scheduling_coordination_and_anti_stall_without_agy_leaks() {
    let (_dir, paths) = test_paths();
    let registry = PromptRegistry::new(paths);

    let admin = registry.get("admin").unwrap().content.to_lowercase();
    assert!(admin.contains("self-contained") && admin.contains("disjoint"));
    assert!(admin.contains("lean") && admin.contains("swarm:<task_id>"));
    assert!(admin.contains("stall") && admin.contains("circular") && admin.contains("hot handoff"));
    assert!(admin.contains("blackboard key") && admin.contains("inbox"));

    let planner = registry.get("planner").unwrap().content.to_lowercase();
    assert!(planner.contains("disjoint") && planner.contains("scouting"));
    assert!(planner.contains("self-contained") && planner.contains("dependent"));
    assert!(planner.contains("swarm:<task_id>") && planner.contains("circular"));

    let worker = registry.get("worker").unwrap().content.to_lowercase();
    assert!(worker.contains("results, not status") && worker.contains("chatter"));
    assert!(worker.contains("swarm:<task_id>") && worker.contains("handoff.md"));
    assert!(worker.contains("depend"));

    let reviewer = registry.get("reviewer").unwrap().content.to_lowercase();
    assert!(reviewer.contains("cross-slice") && reviewer.contains("dependent"));
    assert!(reviewer.contains("batch") && reviewer.contains("owning worker fixes"));
    assert!(reviewer.contains("re-check") || reviewer.contains("full"));

    let forbidden_agy_tokens = [
        "swarm_wait",
        "read_board",
        "post_message",
        "swarm_narrator",
        "swarm_monitor",
        "swarm_pane",
        "open_board",
        "tail_from_seq",
        "view.json",
        "plan.json",
        "manage_task",
    ];
    for rec in registry.list().unwrap() {
        let lower = rec.content.to_lowercase();
        for token in forbidden_agy_tokens {
            assert!(
                !lower.contains(token),
                "role {} leaked AGY internal token '{token}'",
                rec.role
            );
        }
    }
}
