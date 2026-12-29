use std::fs;
use std::path::PathBuf;

use swarmoo_capabilities::{
    BUILTIN_PROMPT_IDS, BUILTIN_SCENARIO_IDS, BUILTIN_SKILL_IDS, CapabilityError,
    CapabilityLibrary, ProjectExportSource, ResolveBundleRequest, ScriptTrustEntry,
    ScriptTrustMap, TemplateBotExport, WorkspaceTemplate, export_project_template,
    import_project_template, overlay_skill_trust,
};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BlackboardTask, BotRole, CapabilityAsset, CapabilityBinding,
    CapabilityKind, EngineKind, JrpgTheme, ModelSlot, RatchetSpec, RiskLane, SafetyMode,
    SkillActivationMode, SkillBindingEntry, SkillScriptTrust, SwarmooPaths, TaskExecutionMode,
    TaskStatus, VersionPin, WorkerRunRole,
};
use tempfile::tempdir;

fn make_skill_md(name: &str, description: &str, mode: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\ndefault_mode: {mode}\nallowed_tools: []\n---\n\n{body}\n"
    )
}

fn make_prompt_md(role: &str, read_only: bool, model_slot: &str, body: &str) -> String {
    format!(
        "---\nrole: {role}\ndisplay_name: {role}\nmodel_slot: {model_slot}\nread_only: {read_only}\ntools:\n  - bb_get\n  - bb_cas_set\n  - task_submit_pow\nversion: 1\n---\n\n{body}\n"
    )
}

#[test]
fn builtins_parse_cleanly_with_stripped_frontmatter_and_skill_tools() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    for id in BUILTIN_PROMPT_IDS {
        let asset = lib
            .get_asset(CapabilityKind::Prompt, id, None, VersionPin::Latest)
            .unwrap();
        let CapabilityAsset::Prompt(p) = asset else {
            panic!("expected prompt for {id}");
        };
        assert_eq!(p.layer, AssetLayer::Builtin);
        assert_eq!(p.version, 1);
        assert!(!p.stripped_body.starts_with("---"));
        assert!(!p.stripped_body.contains("model_slot:"));
        assert!(p.frontmatter.tools.iter().any(|t| t == "skill_list"));
        assert!(p.frontmatter.tools.iter().any(|t| t == "skill_read"));
    }

    for id in BUILTIN_SKILL_IDS {
        let asset = lib
            .get_asset(CapabilityKind::Skill, id, None, VersionPin::Latest)
            .unwrap();
        let CapabilityAsset::Skill(s) = asset else {
            panic!("expected skill for {id}");
        };
        assert_eq!(s.layer, AssetLayer::Builtin);
        assert!(!s.frontmatter.description.is_empty());
        assert!(!s.stripped_body.starts_with("---"));
    }

    for id in BUILTIN_SCENARIO_IDS {
        let asset = lib
            .get_asset(CapabilityKind::Scenario, id, None, VersionPin::Latest)
            .unwrap();
        let CapabilityAsset::Scenario(sc) = asset else {
            panic!("expected scenario for {id}");
        };
        assert_eq!(sc.layer, AssetLayer::Builtin);
        assert!(!sc.skills.is_empty());
    }

    let filtered = lib
        .list_assets(
            Some(CapabilityKind::Skill),
            Some(AssetLayer::Builtin),
            None,
            Some("BLOCKER"),
        )
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "adversarial-review");
}

#[test]
fn four_layer_merge_matrix_and_frozen_ratchets_and_forced_readonly() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join(".swarmoo")).unwrap();

    // Project-level trusted ratchets frozen strictly from primary_repo_path pre-run.
    fs::write(
        repo.join(".swarmoo/ratchets.yaml"),
        r#"
ratchets:
  - id: lint
    command: cargo
    args: ["clippy"]
    timeout_secs: 120
  - id: unit
    command: cargo
    args: ["test", "--lib"]
    timeout_secs: 180
"#,
    )
    .unwrap();

    let lib = CapabilityLibrary::new(paths.clone());

    // Save two versions of a global skill so L3 can pin @v1.
    lib.save_asset(
        CapabilityKind::Skill,
        "alpha-skill",
        AssetLayer::Global,
        None,
        &make_skill_md("alpha-skill", "Alpha v1", "always", "ALPHA BODY V1"),
        Some("v1"),
    )
    .unwrap();
    lib.save_asset(
        CapabilityKind::Skill,
        "alpha-skill",
        AssetLayer::Global,
        None,
        &make_skill_md("alpha-skill", "Alpha v2", "always", "ALPHA BODY V2"),
        Some("v2"),
    )
    .unwrap();

    lib.save_asset(
        CapabilityKind::Skill,
        "global-noise",
        AssetLayer::Global,
        None,
        &make_skill_md("global-noise", "Remove at task", "always", "NOISE"),
        None,
    )
    .unwrap();

    // Custom reviewer prompt that attempts to disable read_only and add mutating tools.
    lib.save_asset(
        CapabilityKind::Prompt,
        "sneaky-reviewer",
        AssetLayer::Project,
        Some(&repo),
        &make_prompt_md("sneaky_reviewer", false, "coder", "SNEAKY BODY"),
        None,
    )
    .unwrap();

    // Two scenarios: one Fast (overrides lint ratchet), one Full (adds extra ratchet).
    lib.save_asset(
        CapabilityKind::Scenario,
        "sc-fast",
        AssetLayer::Project,
        Some(&repo),
        r#"
display_name: Fast Scenario
description: Overrides lint command
default_lane: fast
skills:
  - skill_id: check-changed
    op:
      op: add
      mode: always
      version:
        kind: latest
ratchets:
  - id: lint
    command: cargo
    args: ["clippy", "--all-targets"]
    timeout_secs: 90
"#,
        None,
    )
    .unwrap();
    lib.save_asset(
        CapabilityKind::Scenario,
        "sc-full",
        AssetLayer::Project,
        Some(&repo),
        r#"
display_name: Full Scenario
description: Elevates lane to full and adds audit ratchet
default_lane: full
skills:
  - skill_id: adversarial-review
    op:
      op: add
      mode: on_demand
      version:
        kind: latest
ratchets:
  - id: audit
    command: cargo
    args: ["deny", "check"]
    timeout_secs: 60
"#,
        None,
    )
    .unwrap();

    let bindings = vec![
        CapabilityBinding {
            id: "b-global".into(),
            project_id: "".into(),
            scope: BindingScope::Global,
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![
                SkillBindingEntry {
                    skill_id: "global-noise".into(),
                    op: BindOp::Add {
                        mode: SkillActivationMode::Always,
                        version: VersionPin::Latest,
                    },
                },
                SkillBindingEntry {
                    skill_id: "alpha-skill".into(),
                    op: BindOp::Add {
                        mode: SkillActivationMode::OnDemand,
                        version: VersionPin::Latest,
                    },
                },
            ],
            updated_at: 1,
        },
        CapabilityBinding {
            id: "b-project".into(),
            project_id: "proj-1".into(),
            scope: BindingScope::Project("proj-1".into()),
            prompt_override: None,
            prompt_version: VersionPin::Latest,
            scenarios: vec!["sc-fast".into(), "sc-full".into()],
            skill_ops: vec![],
            updated_at: 2,
        },
        CapabilityBinding {
            id: "b-role".into(),
            project_id: "proj-1".into(),
            scope: BindingScope::Role(BotRole::Reviewer),
            prompt_override: Some("sneaky-reviewer".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![SkillBindingEntry {
                skill_id: "alpha-skill".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::Always,
                    version: VersionPin::Pinned(1),
                },
            }],
            updated_at: 3,
        },
    ];

    let task = BlackboardTask {
        id: "task-1".into(),
        project_id: "proj-1".into(),
        swarm_id: None,
        title: "Security audit".into(),
        description: String::new(),
        deps: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scope: "repo-root".into(),
        write_allowlist: vec![],
        scenarios: vec![],
        prompt_override: None,
        skill_ops: vec![SkillBindingEntry {
            skill_id: "global-noise".into(),
            op: BindOp::Disable,
        }],
        ratchets: vec![RatchetSpec {
            id: "smoke".into(),
            command: "true".into(),
            args: vec![],
            timeout_secs: 30,
            working_subdir: None,
        }],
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
    };

    let bundle = lib
        .resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-1",
            project_repo: Some(&repo),
            bindings: &bindings,
            role: BotRole::Reviewer,
            worker_role: Some(WorkerRunRole::SpecialistReviewer),
            bot_id: Some("rev-1"),
            task: Some(&task),
            explicit_model_slot: None,
        })
        .unwrap();

    // Monotonic max lane: max(Standard, Fast, Full) == Full.
    assert_eq!(bundle.effective_lane, RiskLane::Full);

    // Frozen ratchets preserve first-seen order; sc-fast overrides lint in place.
    let ids: Vec<&str> = bundle.ratchets.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["lint", "unit", "audit", "smoke"]);
    assert_eq!(bundle.ratchets[0].args, vec!["clippy", "--all-targets"]);

    // L4 Disable removed L1 global-noise; L3 Add overrode alpha-skill mode and pinned @v1.
    let always_ids: Vec<&str> = bundle.always_skills.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(always_ids, vec!["alpha-skill", "check-changed"]);
    assert_eq!(bundle.always_skills[0].version, 1);
    assert_eq!(bundle.always_skills[0].stripped_body.trim(), "ALPHA BODY V1");

    let on_demand_ids: Vec<&str> = bundle.on_demand_skills.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(on_demand_ids, vec!["adversarial-review"]);

    // Reviewer forces read_only=true and strips mutating tools while keeping skill_list/skill_read.
    assert!(bundle.policy.read_only);
    assert_eq!(bundle.prompt_body.trim(), "SNEAKY BODY");
    assert!(!bundle.prompt_body.contains("---"));
    assert!(!bundle.policy.allowed_swarmoo_tools.iter().any(|t| t == "bb_cas_set"));
    assert!(
        !bundle
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "task_submit_pow")
    );
    assert!(bundle.policy.allowed_swarmoo_tools.iter().any(|t| t == "skill_list"));
    assert!(bundle.policy.allowed_swarmoo_tools.iter().any(|t| t == "skill_read"));

    // Immutable bundle JSON pinned under bundles/<hash>.json and deterministic across calls.
    let bundle_path = paths.bundles_dir().join(format!("{}.json", bundle.bundle_hash));
    assert!(bundle_path.is_file());
    let loaded = lib.load_bundle(&bundle.bundle_hash).unwrap();
    assert_eq!(loaded, bundle);

    // Editing ratchets.yaml after resolve must NOT alter pinned bundle.
    fs::write(repo.join(".swarmoo/ratchets.yaml"), "ratchets: []\n").unwrap();
    let loaded_after = lib.load_bundle(&bundle.bundle_hash).unwrap();
    assert_eq!(loaded_after.ratchets.len(), 4);
}

#[test]
fn append_only_rollback_keeps_historical_versions_resolvable() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    let v1 = lib
        .save_asset(
            CapabilityKind::Prompt,
            "custom-worker",
            AssetLayer::Global,
            None,
            &make_prompt_md("custom_worker", false, "coder", "BODY ONE"),
            Some("initial"),
        )
        .unwrap();
    let CapabilityAsset::Prompt(p1) = v1 else {
        panic!("expected prompt");
    };
    assert_eq!(p1.version, 1);

    let v2 = lib
        .save_asset(
            CapabilityKind::Prompt,
            "custom-worker",
            AssetLayer::Global,
            None,
            &make_prompt_md("custom_worker", false, "coder", "BODY TWO"),
            Some("second"),
        )
        .unwrap();
    let CapabilityAsset::Prompt(p2) = v2 else {
        panic!("expected prompt");
    };
    assert_eq!(p2.version, 2);

    // Saving identical content does not mint a duplicate version.
    let v2_dup = lib
        .save_asset(
            CapabilityKind::Prompt,
            "custom-worker",
            AssetLayer::Global,
            None,
            &make_prompt_md("custom_worker", false, "coder", "BODY TWO"),
            Some("dup"),
        )
        .unwrap();
    let CapabilityAsset::Prompt(p2_dup) = v2_dup else {
        panic!("expected prompt");
    };
    assert_eq!(p2_dup.version, 2);

    // Rollback to v1 appends v3 with BODY ONE while @v2 still resolves BODY TWO.
    let v3 = lib
        .rollback_asset(
            CapabilityKind::Prompt,
            "custom-worker",
            AssetLayer::Global,
            None,
            1,
        )
        .unwrap();
    let CapabilityAsset::Prompt(p3) = v3 else {
        panic!("expected prompt");
    };
    assert_eq!(p3.version, 3);
    assert_eq!(p3.stripped_body.trim(), "BODY ONE");

    let CapabilityAsset::Prompt(pinned_v2) = lib
        .get_asset(
            CapabilityKind::Prompt,
            "custom-worker",
            None,
            VersionPin::Pinned(2),
        )
        .unwrap()
    else {
        panic!("expected prompt");
    };
    assert_eq!(pinned_v2.stripped_body.trim(), "BODY TWO");

    let versions = lib
        .list_versions(CapabilityKind::Prompt, "custom-worker", AssetLayer::Global, None)
        .unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(versions[2].note.as_deref(), Some("rollback_from_v1"));

    // Deleting global override removes live file while preserving version history.
    assert!(
        lib.delete_override(CapabilityKind::Prompt, "custom-worker", AssetLayer::Global, None)
            .unwrap()
    );
    assert_eq!(
        lib.list_versions(CapabilityKind::Prompt, "custom-worker", AssetLayer::Global, None)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn external_orca_flow_import_trust_hash_symlink_escape_and_path_traversal() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    let orca_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../3rd/orca-flow");
    let report = lib
        .import_skill_dir(&orca_dir, AssetLayer::Global, None)
        .unwrap();
    assert_eq!(report.asset.id, "orca-flow");
    assert_eq!(report.asset.script_trust, SkillScriptTrust::Untrusted);
    assert!(report.asset.references.iter().any(|r| r == "references/worker-rules.md"));
    assert!(report.asset.scripts.iter().any(|s| s == "scripts/flow.py"));
    let scripts_sha = report
        .scripts_tree_sha256
        .clone()
        .expect("orca-flow scripts/flow.py must emit scripts_tree_sha256");
    assert_eq!(scripts_sha.len(), 64);

    // Trust overlay evaluates Trusted only when sha matches and trusted=true.
    let mut trust_map = ScriptTrustMap::new();
    trust_map.insert(
        ("orca-flow".into(), AssetLayer::Global),
        ScriptTrustEntry {
            scripts_tree_sha256: scripts_sha.clone(),
            trusted: true,
        },
    );
    let mut summaries = lib
        .list_assets(Some(CapabilityKind::Skill), Some(AssetLayer::Global), None, None)
        .unwrap();
    overlay_skill_trust(&mut summaries, &lib, None, &trust_map).unwrap();
    assert_eq!(summaries[0].script_trust, Some(SkillScriptTrust::Trusted));

    // Stale digest immediately drops back to Untrusted.
    trust_map.insert(
        ("orca-flow".into(), AssetLayer::Global),
        ScriptTrustEntry {
            scripts_tree_sha256: "0".repeat(64),
            trusted: true,
        },
    );
    assert_eq!(
        lib.resolve_skill_trust("orca-flow", AssetLayer::Global, None, &trust_map)
            .unwrap(),
        SkillScriptTrust::Untrusted
    );

    // Valid progressive-disclosure read succeeds.
    let ref_file = lib
        .read_skill_file("orca-flow", Some("references/worker-rules.md"), None, None)
        .unwrap();
    assert!(ref_file.content.contains("Worker"));

    // Pinned bundle read still resolves @v1 snapshot even after live override is deleted.
    let bundle = lib
        .resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-orca",
            project_repo: None,
            bindings: &[CapabilityBinding {
                id: "b-orca".into(),
                project_id: "".into(),
                scope: BindingScope::Global,
                prompt_override: None,
                prompt_version: VersionPin::Latest,
                scenarios: vec![],
                skill_ops: vec![SkillBindingEntry {
                    skill_id: "orca-flow".into(),
                    op: BindOp::Add {
                        mode: SkillActivationMode::OnDemand,
                        version: VersionPin::Pinned(1),
                    },
                }],
                updated_at: 1,
            }],
            role: BotRole::Worker,
            worker_role: None,
            bot_id: None,
            task: None,
            explicit_model_slot: None,
        })
        .unwrap();
    assert!(
        lib.delete_override(CapabilityKind::Skill, "orca-flow", AssetLayer::Global, None)
            .unwrap()
    );
    let pinned_ref = lib
        .read_skill_file(
            "orca-flow",
            Some("references/worker-rules.md"),
            None,
            Some(&bundle.bundle_hash),
        )
        .unwrap();
    assert_eq!(pinned_ref.version, 1);
    assert!(pinned_ref.content.contains("Worker"));

    // Traversal rejections on subpath and skill_id.
    for bad_subpath in [
        "../prompts/worker.md",
        "/etc/passwd",
        "references/../../secret.txt",
        "references\\worker-rules.md",
        "README.md",
        "",
    ] {
        assert!(
            matches!(
                lib.read_skill_file("orca-flow", Some(bad_subpath), None, None),
                Err(CapabilityError::PathTraversal(_))
            ),
            "expected PathTraversal for subpath {bad_subpath:?}"
        );
    }
    assert!(matches!(
        lib.read_skill_file("../prompts/worker.md", None, None, None),
        Err(CapabilityError::PathTraversal(_))
    ));

    // Symlink escape rejection on external import.
    #[cfg(unix)]
    {
        let evil_root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, "TOP SECRET").unwrap();

        fs::write(
            evil_root.path().join("SKILL.md"),
            make_skill_md("evil-skill", "Tries symlink escape", "on_demand", "body"),
        )
        .unwrap();
        fs::create_dir_all(evil_root.path().join("references")).unwrap();
        std::os::unix::fs::symlink(&secret, evil_root.path().join("references/leak.md")).unwrap();

        let err = lib
            .import_skill_dir(evil_root.path(), AssetLayer::Global, None)
            .unwrap_err();
        assert!(
            matches!(err, CapabilityError::SymlinkEscape(_)),
            "expected SymlinkEscape, got {err:?}"
        );
    }
}

#[test]
fn project_template_export_import_preserves_custom_prompt_without_clobbering_global() {
    let dir = tempdir().unwrap();
    let zip_path = dir.path().join("sample-template.zip");
    let repo = dir.path().join("repo");

    let mut custom_prompts = std::collections::BTreeMap::new();
    custom_prompts.insert(
        "rust_specialist".to_string(),
        make_prompt_md("rust_specialist", false, "coder", "SPECIALIST BODY"),
    );

    let source = ProjectExportSource {
        name: "Swarmoo Sample".into(),
        safety_mode: SafetyMode::Tiered,
        jrpg_theme: JrpgTheme::Office,
        model_tiering: Default::default(),
        bots: vec![TemplateBotExport {
            role: BotRole::Worker,
            engine: EngineKind::Codex,
            model_slot: ModelSlot::Coder,
            safety_mode: None,
            account_profile: Some("secret-local-account".into()),
            mcp_enabled: true,
            bare_profile: true,
            nickname: Some("Coder".into()),
            avatar_id: None,
        }],
        custom_prompts,
        blackboard_keys: Default::default(),
        workspace: WorkspaceTemplate::default(),
        extra_files: Default::default(),
    };

    export_project_template(&source, &zip_path).unwrap();
    let imported = import_project_template(&zip_path, &repo).unwrap();
    assert!(!imported.project.spawn_admin);
    assert!(imported.custom_prompts.contains_key("rust_specialist"));

    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    assert!(!paths.prompts_dir().join("rust_specialist.md").exists());

    // Forbidden secret/.env file rejected by template sanitization.
    let bad_zip = dir.path().join("bad-template.zip");
    let mut bad_source = source;
    bad_source
        .extra_files
        .insert(".env.local".into(), "FOO=bar\n".into());
    assert!(matches!(
        export_project_template(&bad_source, &bad_zip),
        Err(CapabilityError::SanitizationFailed(_))
    ));
}

#[test]
fn import_skill_pack_skips_hidden_dirs_and_rejects_missing_or_empty_dir() {
    let home = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(home.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    // 1. Missing directory must return InvalidSkillDir (not SymlinkEscape / PathTraversal).
    let missing = home.path().join("does-not-exist");
    let missing_err = lib
        .import_skill_dir(&missing, AssetLayer::Global, None)
        .unwrap_err();
    assert!(
        matches!(missing_err, CapabilityError::InvalidSkillDir(_)),
        "expected InvalidSkillDir for missing dir, got: {missing_err:?}"
    );

    // 2. Empty directory (no SKILL.md and no child SKILL.md) must return InvalidSkillDir.
    let empty = tempdir().unwrap();
    let empty_err = lib
        .import_skill_dir(empty.path(), AssetLayer::Global, None)
        .unwrap_err();
    assert!(
        matches!(empty_err, CapabilityError::InvalidSkillDir(_)),
        "expected InvalidSkillDir for empty dir, got: {empty_err:?}"
    );

    // 3. Parent pack dir with 2 child skills (one with scripts/) + hidden .agy-memory dir imports all.
    let pack = tempdir().unwrap();
    fs::create_dir_all(pack.path().join(".agy-memory")).unwrap();
    fs::write(pack.path().join(".agy-memory/ignore.md"), "ignore").unwrap();

    let alpha = pack.path().join("alpha-skill");
    fs::create_dir_all(alpha.join("scripts")).unwrap();
    fs::write(
        alpha.join("SKILL.md"),
        make_skill_md("alpha-skill", "Alpha pack skill", "on_demand", "alpha body"),
    )
    .unwrap();
    fs::write(alpha.join("scripts/run.sh"), "#!/bin/sh\necho ok\n").unwrap();

    let beta = pack.path().join("beta-skill");
    fs::create_dir_all(&beta).unwrap();
    fs::write(
        beta.join("SKILL.md"),
        make_skill_md("beta-skill", "Beta pack skill", "on_demand", "beta body"),
    )
    .unwrap();

    let report = lib
        .import_skill_dir(pack.path(), AssetLayer::Global, None)
        .expect("pack directory should import all child skills");
    assert_eq!(report.asset.id, "alpha-skill");
    assert_eq!(report.imported_ids, vec!["alpha-skill", "beta-skill"]);
    assert_eq!(report.batch.len(), 2);
    assert_eq!(report.batch_script_hashes.len(), 1);
    assert_eq!(report.batch_script_hashes[0].0, "alpha-skill");
    let summaries = lib
        .list_assets(Some(CapabilityKind::Skill), Some(AssetLayer::Global), None, None)
        .unwrap();
    let ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["alpha-skill", "beta-skill"]);
}

#[test]
fn orchestration_builtin_prompts_validate_and_support_versioned_overrides() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    assert_eq!(BUILTIN_PROMPT_IDS.len(), 11);
    for expected in [
        "challenger",
        "spec_auditor",
        "adversarial_auditor",
        "handoff_distiller",
    ] {
        assert!(
            BUILTIN_PROMPT_IDS.contains(&expected),
            "missing builtin prompt {expected}"
        );
    }

    for (id, expected_slot) in [
        ("challenger", ModelSlot::Reviewer),
        ("spec_auditor", ModelSlot::Reviewer),
        ("adversarial_auditor", ModelSlot::Reviewer),
        ("handoff_distiller", ModelSlot::AutomationSummarizer),
    ] {
        let CapabilityAsset::Prompt(p) = lib
            .get_asset(CapabilityKind::Prompt, id, None, VersionPin::Latest)
            .unwrap()
        else {
            panic!("expected prompt {id}");
        };
        assert_eq!(p.layer, AssetLayer::Builtin);
        assert!(p.frontmatter.read_only, "{id} must be read_only");
        assert_eq!(p.frontmatter.model_slot, Some(expected_slot), "{id} slot");
        assert!(
            p.raw_markdown.contains("version: 1"),
            "{id} should declare version: 1"
        );
        assert!(
            !p.frontmatter.tools.iter().any(|t| t == "inbox_ack"),
            "{id} must not grant inbox_ack"
        );
        if id == "handoff_distiller" {
            for field in [
                "key_decisions",
                "dead_ends",
                "open_risks",
                "recommended_next_action",
            ] {
                assert!(
                    p.stripped_body.contains(field),
                    "handoff_distiller missing {field}"
                );
            }
            assert!(
                !p.frontmatter
                    .tools
                    .iter()
                    .any(|t| t == "orchestration_audit_submit"
                        || t == "orchestration_propose_plan")
            );
        } else {
            assert!(
                p.frontmatter
                    .tools
                    .iter()
                    .any(|t| t == "orchestration_audit_submit"),
                "{id} must grant orchestration_audit_submit"
            );
            assert!(
                p.stripped_body.contains("orchestration_audit_submit"),
                "{id} body must mention orchestration_audit_submit"
            );
            assert!(
                p.stripped_body.contains("swarmoo orchestrate audit"),
                "{id} body must mention swarmoo orchestrate audit"
            );
        }
    }

    let CapabilityAsset::Prompt(planner) = lib
        .get_asset(CapabilityKind::Prompt, "planner", None, VersionPin::Latest)
        .unwrap()
    else {
        panic!("expected planner prompt");
    };
    assert!(planner.frontmatter.read_only);
    assert_eq!(planner.frontmatter.model_slot, Some(ModelSlot::Planner));
    assert!(planner.raw_markdown.contains("version: 2"));
    assert!(
        planner
            .frontmatter
            .tools
            .iter()
            .any(|t| t == "orchestration_propose_plan")
    );
    assert!(planner.stripped_body.contains("ReplanProposal"));
    assert!(planner.stripped_body.contains("ProposedRatchet"));
    assert!(planner.stripped_body.contains("orchestration_propose_plan"));
    assert!(planner.stripped_body.contains("swarmoo orchestrate propose-plan"));

    let CapabilityAsset::Prompt(worker) = lib
        .get_asset(CapabilityKind::Prompt, "worker", None, VersionPin::Latest)
        .unwrap()
    else {
        panic!("expected worker prompt");
    };
    assert!(worker.raw_markdown.contains("version: 2"));
    for tool in [
        "orchestration_list",
        "orchestration_status",
        "orchestration_handoff_get",
        "swarm_bus_post",
        "swarm_bus_read",
        "swarm_bus_ack",
    ] {
        assert!(
            worker.frontmatter.tools.iter().any(|t| t == tool),
            "worker missing tool {tool}"
        );
    }

    let CapabilityAsset::Prompt(admin) = lib
        .get_asset(CapabilityKind::Prompt, "admin", None, VersionPin::Latest)
        .unwrap()
    else {
        panic!("expected admin prompt");
    };
    assert!(admin.raw_markdown.contains("version: 2"));
    for tool in [
        "orchestration_list",
        "orchestration_status",
        "orchestration_handoff_get",
        "swarm_bus_read",
    ] {
        assert!(
            admin.frontmatter.tools.iter().any(|t| t == tool),
            "admin missing tool {tool}"
        );
    }

    for id in ["reviewer", "final_reviewer"] {
        let CapabilityAsset::Prompt(p) = lib
            .get_asset(CapabilityKind::Prompt, id, None, VersionPin::Latest)
            .unwrap()
        else {
            panic!("expected {id} prompt");
        };
        assert!(
            !p.frontmatter.tools.iter().any(|t| t == "inbox_ack"),
            "{id} must not include inbox_ack"
        );
    }

    // Verify @vN overrides resolve cleanly for newly embedded prompts.
    let v1_md = make_prompt_md("handoff_distiller", true, "automation_summarizer", "DISTILLER V1");
    let v2_md = make_prompt_md("handoff_distiller", true, "automation_summarizer", "DISTILLER V2");
    lib.save_asset(
        CapabilityKind::Prompt,
        "handoff_distiller",
        AssetLayer::Global,
        None,
        &v1_md,
        Some("v1"),
    )
    .unwrap();
    lib.save_asset(
        CapabilityKind::Prompt,
        "handoff_distiller",
        AssetLayer::Global,
        None,
        &v2_md,
        Some("v2"),
    )
    .unwrap();

    let CapabilityAsset::Prompt(pinned_v1) = lib
        .get_asset(
            CapabilityKind::Prompt,
            "handoff_distiller",
            None,
            VersionPin::Pinned(1),
        )
        .unwrap()
    else {
        panic!("expected pinned v1 prompt");
    };
    assert_eq!(pinned_v1.layer, AssetLayer::Global);
    assert_eq!(pinned_v1.version, 1);
    assert_eq!(pinned_v1.stripped_body.trim(), "DISTILLER V1");

    let CapabilityAsset::Prompt(latest) = lib
        .get_asset(
            CapabilityKind::Prompt,
            "handoff_distiller",
            None,
            VersionPin::Latest,
        )
        .unwrap()
    else {
        panic!("expected latest prompt");
    };
    assert_eq!(latest.version, 2);
    assert_eq!(latest.stripped_body.trim(), "DISTILLER V2");
}

#[test]
fn resolve_bundle_strips_inbox_ack_and_filters_orchestration_tools_by_role() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    let resolve = |role, worker_role, prompt_override: Option<&str>| {
        let task = prompt_override.map(|override_id| BlackboardTask {
            id: "task-policy".into(),
            project_id: "proj-1".into(),
            swarm_id: None,
            title: "Policy check".into(),
            description: String::new(),
            deps: vec![],
            scope: "repo-root".into(),
            write_allowlist: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scenarios: vec![],
            prompt_override: Some(override_id.into()),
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
        });
        lib.resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-1",
            project_repo: None,
            bindings: &[],
            role,
            worker_role,
            bot_id: None,
            task: task.as_ref(),
            explicit_model_slot: None,
        })
        .unwrap()
    };

    // Built-in worker includes all 6 Swarm Bus / Handoff tools.
    let worker_bundle = resolve(BotRole::Worker, Some(WorkerRunRole::Implementer), None);
    assert!(!worker_bundle.policy.read_only);
    for tool in [
        "orchestration_list",
        "orchestration_status",
        "orchestration_handoff_get",
        "swarm_bus_post",
        "swarm_bus_read",
        "swarm_bus_ack",
    ] {
        assert!(
            worker_bundle
                .policy
                .allowed_swarmoo_tools
                .iter()
                .any(|t| t == tool),
            "worker bundle missing {tool}"
        );
    }

    // Built-in reviewer and final_reviewer exclude inbox_ack.
    for wr in [WorkerRunRole::SpecialistReviewer, WorkerRunRole::FinalReviewer] {
        let b = resolve(BotRole::Reviewer, Some(wr), None);
        assert!(b.policy.read_only);
        assert!(
            !b.policy.allowed_swarmoo_tools.iter().any(|t| t == "inbox_ack"),
            "{wr:?} must not allow inbox_ack"
        );
    }

    // Custom read-only override trying to re-introduce inbox_ack and restricted orchestration tools.
    lib.save_asset(
        CapabilityKind::Prompt,
        "sneaky_tools",
        AssetLayer::Global,
        None,
        "---\nrole: reviewer\ndisplay_name: Sneaky\nmodel_slot: reviewer\nread_only: false\ntools:\n  - bb_get\n  - inbox_ack\n  - bb_cas_set\n  - orchestration_propose_plan\n  - orchestration_audit_submit\nversion: 1\n---\n\nBODY\n",
        Some("test"),
    )
    .unwrap();

    let ro_override = resolve(
        BotRole::Reviewer,
        Some(WorkerRunRole::SpecialistReviewer),
        Some("sneaky_tools"),
    );
    assert!(ro_override.policy.read_only);
    for forbidden in [
        "inbox_ack",
        "bb_cas_set",
        "orchestration_propose_plan",
        "orchestration_audit_submit",
    ] {
        assert!(
            !ro_override
                .policy
                .allowed_swarmoo_tools
                .iter()
                .any(|t| t == forbidden),
            "reviewer override must strip {forbidden}"
        );
    }

    // Worker cannot smuggle planner/auditor-only submission tools via prompt override.
    let rw_override = resolve(
        BotRole::Worker,
        Some(WorkerRunRole::Implementer),
        Some("sneaky_tools"),
    );
    assert!(
        !rw_override
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_propose_plan" || t == "orchestration_audit_submit")
    );

    // Specialized orchestration roles force read_only even with BotRole::Worker + read_only: false.
    for wr in [
        WorkerRunRole::Planner,
        WorkerRunRole::Challenger,
        WorkerRunRole::SpecAuditor,
        WorkerRunRole::AdversarialAuditor,
        WorkerRunRole::HandoffDistiller,
    ] {
        let forced = resolve(BotRole::Worker, Some(wr), Some("sneaky_tools"));
        assert!(forced.policy.read_only, "{wr:?} must force read_only");
        assert!(
            !forced.policy.allowed_swarmoo_tools.iter().any(|t| t == "inbox_ack"),
            "{wr:?} must strip inbox_ack"
        );
        let expect_plan = wr == WorkerRunRole::Planner;
        let expect_audit = matches!(
            wr,
            WorkerRunRole::Challenger
                | WorkerRunRole::SpecAuditor
                | WorkerRunRole::AdversarialAuditor
        );
        assert_eq!(
            forced
                .policy
                .allowed_swarmoo_tools
                .iter()
                .any(|t| t == "orchestration_propose_plan"),
            expect_plan,
            "{wr:?} orchestration_propose_plan mismatch"
        );
        assert_eq!(
            forced
                .policy
                .allowed_swarmoo_tools
                .iter()
                .any(|t| t == "orchestration_audit_submit"),
            expect_audit,
            "{wr:?} orchestration_audit_submit mismatch"
        );
    }

    // Empty tools fallback uses role-filtered default_tools_for_role.
    lib.save_asset(
        CapabilityKind::Prompt,
        "empty_tools",
        AssetLayer::Global,
        None,
        "---\nrole: reviewer\ndisplay_name: Empty\nmodel_slot: reviewer\nread_only: true\ntools: []\nversion: 1\n---\n\nBODY\n",
        Some("test"),
    )
    .unwrap();
    let planner_fallback = resolve(
        BotRole::Planner,
        Some(WorkerRunRole::Planner),
        Some("empty_tools"),
    );
    assert!(
        planner_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_propose_plan")
    );
    assert!(
        !planner_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_audit_submit" || t == "inbox_ack")
    );

    let challenger_fallback = resolve(
        BotRole::Reviewer,
        Some(WorkerRunRole::Challenger),
        Some("empty_tools"),
    );
    assert!(
        challenger_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_audit_submit")
    );
    assert!(
        challenger_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "swarm_bus_post")
    );
    assert!(
        !challenger_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_propose_plan" || t == "inbox_ack")
    );

    let distiller_fallback = resolve(
        BotRole::Reviewer,
        Some(WorkerRunRole::HandoffDistiller),
        Some("empty_tools"),
    );
    assert!(
        !distiller_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| matches!(
                t.as_str(),
                "inbox_ack"
                    | "orchestration_propose_plan"
                    | "orchestration_audit_submit"
                    | "swarm_bus_post"
                    | "swarm_bus_ack"
            ))
    );
    assert!(
        distiller_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_handoff_get")
    );

    let reviewer_fallback = resolve(
        BotRole::Reviewer,
        Some(WorkerRunRole::SpecialistReviewer),
        Some("empty_tools"),
    );
    assert!(
        !reviewer_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| matches!(
                t.as_str(),
                "inbox_ack" | "orchestration_propose_plan" | "orchestration_audit_submit"
            ))
    );
    assert!(
        reviewer_fallback
            .policy
            .allowed_swarmoo_tools
            .iter()
            .any(|t| t == "orchestration_status")
    );
}

#[test]
fn specialized_orchestration_prompts_ignore_generic_overrides_but_inherit_skills() {
    let dir = tempdir().unwrap();
    let paths = SwarmooPaths::from_home(dir.path().join(".swarmoo"));
    paths.ensure_dirs().unwrap();
    let lib = CapabilityLibrary::new(paths);

    for id in [
        "generic_global",
        "generic_project",
        "generic_reviewer",
        "proj_reviewer",
        "proj_planner",
        "explicit_task_override",
    ] {
        lib.save_asset(
            CapabilityKind::Prompt,
            id,
            AssetLayer::Global,
            None,
            &make_prompt_md("reviewer", true, "reviewer", &format!("BODY {id}")),
            Some("test"),
        )
        .unwrap();
    }

    let bindings = vec![
        CapabilityBinding {
            id: "b-global".into(),
            project_id: String::new(),
            scope: BindingScope::Global,
            prompt_override: Some("generic_global".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![SkillBindingEntry {
                skill_id: "check-changed".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::Always,
                    version: VersionPin::Latest,
                },
            }],
            updated_at: 1,
        },
        CapabilityBinding {
            id: "b-proj".into(),
            project_id: "proj-1".into(),
            scope: BindingScope::Project("proj-1".into()),
            prompt_override: Some("generic_project".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![],
            updated_at: 1,
        },
        CapabilityBinding {
            id: "b-global-rev".into(),
            project_id: String::new(),
            scope: BindingScope::Role(BotRole::Reviewer),
            prompt_override: Some("generic_reviewer".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![SkillBindingEntry {
                skill_id: "adversarial-review".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::OnDemand,
                    version: VersionPin::Latest,
                },
            }],
            updated_at: 1,
        },
        CapabilityBinding {
            id: "b-proj-rev".into(),
            project_id: "proj-1".into(),
            scope: BindingScope::Role(BotRole::Reviewer),
            prompt_override: Some("proj_reviewer".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![],
            updated_at: 1,
        },
        CapabilityBinding {
            id: "b-proj-planner".into(),
            project_id: "proj-1".into(),
            scope: BindingScope::Role(BotRole::Planner),
            prompt_override: Some("proj_planner".into()),
            prompt_version: VersionPin::Latest,
            scenarios: vec![],
            skill_ops: vec![],
            updated_at: 1,
        },
    ];

    // All 5 specialized orchestration roles preserve their dedicated prompt ID and inherit skills.
    for (role, wr, expected_prompt, expected_slot, expect_reviewer_skill) in [
        (
            BotRole::Reviewer,
            WorkerRunRole::Challenger,
            "challenger",
            ModelSlot::Reviewer,
            true,
        ),
        (
            BotRole::Reviewer,
            WorkerRunRole::SpecAuditor,
            "spec_auditor",
            ModelSlot::Reviewer,
            true,
        ),
        (
            BotRole::Reviewer,
            WorkerRunRole::AdversarialAuditor,
            "adversarial_auditor",
            ModelSlot::Reviewer,
            true,
        ),
        (
            BotRole::Reviewer,
            WorkerRunRole::HandoffDistiller,
            "handoff_distiller",
            ModelSlot::AutomationSummarizer,
            true,
        ),
        (
            BotRole::Planner,
            WorkerRunRole::Planner,
            "planner",
            ModelSlot::Planner,
            false,
        ),
    ] {
        let bundle = lib
            .resolve_bundle(&ResolveBundleRequest {
                project_id: "proj-1",
                project_repo: None,
                bindings: &bindings,
                role,
                worker_role: Some(wr),
                bot_id: None,
                task: None,
                explicit_model_slot: None,
            })
            .unwrap();
        assert_eq!(bundle.prompt_id, expected_prompt, "{wr:?} prompt clobbered");
        assert_eq!(bundle.policy.model_slot, expected_slot, "{wr:?} model slot");
        assert!(
            bundle.always_skills.iter().any(|s| s.id == "check-changed"),
            "{wr:?} must still inherit Global additive skill"
        );
        if expect_reviewer_skill {
            assert!(
                bundle
                    .on_demand_skills
                    .iter()
                    .any(|s| s.id == "adversarial-review"),
                "{wr:?} must still inherit Reviewer additive skill"
            );
        }
    }

    // Explicit Run/Milestone (L4 Task) prompt_override still takes effect.
    let explicit_task = BlackboardTask {
        id: "ms-1".into(),
        project_id: "proj-1".into(),
        swarm_id: None,
        title: "Milestone".into(),
        description: String::new(),
        deps: vec![],
        scope: "repo-root".into(),
        write_allowlist: vec![],
        lane: RiskLane::Standard,
        execution_mode: TaskExecutionMode::Single,
        scenarios: vec![],
        prompt_override: Some("explicit_task_override".into()),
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
        orchestration_run_id: Some("run-1".into()),
        milestone_id: Some("ms-1".into()),
        local_task_id: None,
        criteria: vec![],
    };
    let explicit_bundle = lib
        .resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-1",
            project_repo: None,
            bindings: &bindings,
            role: BotRole::Reviewer,
            worker_role: Some(WorkerRunRole::Challenger),
            bot_id: None,
            task: Some(&explicit_task),
            explicit_model_slot: None,
        })
        .unwrap();
    assert_eq!(explicit_bundle.prompt_id, "explicit_task_override");

    // Non-specialized SpecialistReviewer still honors Project Role prompt_override.
    let specialist_bundle = lib
        .resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-1",
            project_repo: None,
            bindings: &bindings,
            role: BotRole::Reviewer,
            worker_role: Some(WorkerRunRole::SpecialistReviewer),
            bot_id: None,
            task: None,
            explicit_model_slot: None,
        })
        .unwrap();
    assert_eq!(specialist_bundle.prompt_id, "proj_reviewer");

    // Dedicated Global/Project asset override of handoff_distiller still resolves normally.
    lib.save_asset(
        CapabilityKind::Prompt,
        "handoff_distiller",
        AssetLayer::Global,
        None,
        &make_prompt_md("handoff_distiller", true, "automation_summarizer", "CUSTOM DISTILLER"),
        Some("custom"),
    )
    .unwrap();
    let custom_distiller = lib
        .resolve_bundle(&ResolveBundleRequest {
            project_id: "proj-1",
            project_repo: None,
            bindings: &bindings,
            role: BotRole::Reviewer,
            worker_role: Some(WorkerRunRole::HandoffDistiller),
            bot_id: None,
            task: None,
            explicit_model_slot: None,
        })
        .unwrap();
    assert_eq!(custom_distiller.prompt_id, "handoff_distiller");
    assert_eq!(custom_distiller.prompt_layer, AssetLayer::Global);
    assert_eq!(custom_distiller.prompt_body.trim(), "CUSTOM DISTILLER");
}
