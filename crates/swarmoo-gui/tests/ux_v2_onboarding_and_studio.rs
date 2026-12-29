use std::fs;
use std::path::PathBuf;

use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BlackboardTask, BotRole, CapabilityBinding, InboxCategory,
    InboxItem, InboxScope, InboxStatus, IpcEvent, IpcRequest, IpcResponse, Locale, RiskLane,
    SkillActivationMode, SkillBindingEntry, TaskExecutionMode, TaskStatus, VersionPin,
    WorkspaceSnapshot,
};
use swarmoo_gui::capabilities_view::{
    remove_prompt_from_binding, remove_scenario_from_binding, remove_skill_from_binding,
    should_use_two_pane_capabilities, toggle_skill_mode_in_binding,
};
use swarmoo_gui::controller::{GuiController, is_reversible_inbox_item};
use swarmoo_gui::onboarding::{DroppedImport, classify_dropped_paths};

fn make_inbox_item(id: &str, category: InboxCategory, payload_json: &str) -> InboxItem {
    InboxItem {
        id: id.into(),
        scope: InboxScope::User,
        target_bot_id: None,
        project_id: Some("proj-1".into()),
        category,
        status: InboxStatus::Pending,
        payload_json: payload_json.into(),
        pow_evidence_json: None,
        priority: 1,
        created_at: 100,
    }
}

fn make_task(id: &str, title: &str, status: TaskStatus) -> BlackboardTask {
    BlackboardTask {
        id: id.into(),
        project_id: "proj-1".into(),
        swarm_id: None,
        title: title.into(),
        description: "desc".into(),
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
        status,
        pow_status: None,
        pow_evidence_json: None,
        review_rounds: 0,
        ratchet_attempts: 0,
        review_reports: vec![],
        orchestration_run_id: None,
        milestone_id: None,
        local_task_id: None,
        criteria: vec![],
    }
}

#[test]
fn classify_dropped_paths_distinguishes_skill_packs_and_multi_project_workspaces() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Skill pack dir (like 3rd/matt: hidden .agy-memory + child dirs with SKILL.md).
    let pack = tmp.path().join("matt-pack");
    fs::create_dir_all(pack.join(".agy-memory")).unwrap();
    fs::create_dir_all(pack.join("tdd")).unwrap();
    fs::write(pack.join("tdd/SKILL.md"), "---\nname: tdd\n---\n").unwrap();
    fs::create_dir_all(pack.join("code-review")).unwrap();
    fs::write(
        pack.join("code-review/SKILL.md"),
        "---\nname: code-review\n---\n",
    )
    .unwrap();

    // 2. Single leaf skill dir.
    let single_skill = tmp.path().join("solo-skill");
    fs::create_dir_all(&single_skill).unwrap();
    fs::write(single_skill.join("SKILL.md"), "---\nname: solo\n---\n").unwrap();

    // 3. Parent workspace holding multiple project repos (like tmp/project-1..10).
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(ws.join(".hidden")).unwrap();
    fs::create_dir_all(ws.join("project-1/.git")).unwrap();
    fs::create_dir_all(ws.join("project-2")).unwrap();

    let mut plain_file = tmp.path().join("README.md");
    fs::write(&plain_file, "ignore").unwrap();

    let classified = classify_dropped_paths(&[pack.clone(), single_skill.clone(), ws.clone(), plain_file.clone()]);
    assert!(classified.skill_dirs.contains(&pack));
    assert!(classified.skill_dirs.contains(&single_skill));
    assert_eq!(classified.skill_dirs.len(), 2);

    let project_names: Vec<&str> = classified
        .projects
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(project_names, vec!["project-1", "project-2"]);

    // Single repo dir stays a single project (not expanded into src/, crates/, etc.).
    let single_repo = tmp.path().join("my-app");
    fs::create_dir_all(single_repo.join(".git")).unwrap();
    fs::create_dir_all(single_repo.join("src")).unwrap();
    let repo_res: DroppedImport = classify_dropped_paths(&[single_repo.clone()]);
    assert!(repo_res.skill_dirs.is_empty());
    assert_eq!(repo_res.projects.len(), 1);
    assert_eq!(repo_res.projects[0].primary_repo_path, PathBuf::from(&single_repo));
    plain_file.clear();
}

#[test]
fn per_chip_unbind_and_mode_toggle_preserve_other_binding_entries() {
    let mut binding = CapabilityBinding {
        id: "bind-proj-1-project-proj-1".into(),
        project_id: "proj-1".into(),
        scope: BindingScope::Project("proj-1".into()),
        prompt_override: Some("rust-worker".into()),
        prompt_version: VersionPin::Latest,
        scenarios: vec!["critical-full".into(), "fast-fix".into()],
        skill_ops: vec![
            SkillBindingEntry {
                skill_id: "tdd".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::OnDemand,
                    version: VersionPin::Latest,
                },
            },
            SkillBindingEntry {
                skill_id: "code-review".into(),
                op: BindOp::Add {
                    mode: SkillActivationMode::Always,
                    version: VersionPin::Latest,
                },
            },
        ],
        updated_at: 1,
    };

    assert!(toggle_skill_mode_in_binding(&mut binding, "tdd"));
    assert_eq!(
        binding.skill_ops[0].op,
        BindOp::Add {
            mode: SkillActivationMode::Always,
            version: VersionPin::Latest,
        }
    );

    // Removing one skill must NOT wipe the other skill, scenarios, or prompt override.
    assert!(remove_skill_from_binding(&mut binding, "tdd"));
    assert_eq!(binding.skill_ops.len(), 1);
    assert_eq!(binding.skill_ops[0].skill_id, "code-review");
    assert_eq!(binding.scenarios.len(), 2);
    assert_eq!(binding.prompt_override.as_deref(), Some("rust-worker"));

    assert!(remove_scenario_from_binding(&mut binding, "fast-fix"));
    assert_eq!(binding.scenarios, vec!["critical-full"]);

    assert!(remove_prompt_from_binding(&mut binding));
    assert_eq!(binding.prompt_override, None);

    // Compact 1024x700 uses 2-pane mode; wide viewports use 3-pane mode.
    assert!(should_use_two_pane_capabilities(960.0));
    assert!(should_use_two_pane_capabilities(1024.0));
    assert!(!should_use_two_pane_capabilities(1200.0));
}

#[test]
fn optimistic_mutations_humanize_toasts_and_roll_back_on_error() {
    let mut ctrl = GuiController::new();
    ctrl.locale = Locale::En;
    let blocker = make_inbox_item("inb-blocker", InboxCategory::Blocker, r#"{"kind":"worker_run_failed"}"#);
    let approval = make_inbox_item("inb-app", InboxCategory::Approval, r#"{"kind":"cli_prompt"}"#);
    let race_dec = make_inbox_item(
        "inb-race",
        InboxCategory::Decision,
        r#"{"kind":"single_engine_race_confirm"}"#,
    );
    assert!(is_reversible_inbox_item(&blocker));
    assert!(!is_reversible_inbox_item(&approval));
    assert!(!is_reversible_inbox_item(&race_dec));

    ctrl.snapshot = WorkspaceSnapshot {
        user_inbox: vec![blocker.clone(), approval.clone(), race_dec.clone()],
        ..WorkspaceSnapshot::default()
    };

    // 1. Optimistic inbox resolve updates status immediately (0ms) and records Undo target.
    ctrl.resolve_inbox("inb-blocker", true, None);
    let reqs = ctrl.drain_requests();
    let resolve_req = reqs
        .iter()
        .find(|r| matches!(r, IpcRequest::InboxResolve { item_id, .. } if item_id == "inb-blocker"))
        .unwrap()
        .clone();
    assert_eq!(ctrl.snapshot.user_inbox[0].status, InboxStatus::Approved);
    assert_eq!(ctrl.last_resolved_inbox_id.as_deref(), Some("inb-blocker"));
    let toast_text = ctrl.toast.as_ref().unwrap().text.clone();
    assert!(
        toast_text.contains("Blocker dismissed") && !toast_text.contains("Approved"),
        "expected humanized blocker toast, got: {toast_text}"
    );

    // Error rolls status back cleanly.
    ctrl.apply_response(
        resolve_req,
        IpcResponse::Error {
            code: "conflict".into(),
            message: "boom".into(),
        },
    );
    assert_eq!(ctrl.snapshot.user_inbox[0].status, InboxStatus::Pending);
    assert_eq!(ctrl.last_resolved_inbox_id, None);

    // Resolving an Approval does NOT record Undo target.
    ctrl.resolve_inbox("inb-app", true, None);
    assert_eq!(ctrl.last_resolved_inbox_id, None);

    // 2. Optimistic chat append rolls back on Error.
    ctrl.post_chat("proj-1", "hello world");
    let chat_req = ctrl
        .drain_requests()
        .into_iter()
        .find(|r| matches!(r, IpcRequest::ChatPost { .. }))
        .unwrap();
    assert_eq!(ctrl.chat_messages.len(), 1);
    assert_eq!(ctrl.chat_messages[0].content, "hello world");
    ctrl.apply_response(
        chat_req,
        IpcResponse::Error {
            code: "internal".into(),
            message: "offline".into(),
        },
    );
    assert!(ctrl.chat_messages.is_empty());

    // 3. Optimistic binding upsert humanizes toast (never leaks raw bind-proj-... ID) & rolls back.
    let binding = CapabilityBinding {
        id: "bind-proj-very-long-uuid-1234567890-abcdef".into(),
        project_id: "proj-1".into(),
        scope: BindingScope::Project("proj-1".into()),
        prompt_override: None,
        prompt_version: VersionPin::Latest,
        scenarios: vec![],
        skill_ops: vec![SkillBindingEntry {
            skill_id: "code-review".into(),
            op: BindOp::Add {
                mode: SkillActivationMode::OnDemand,
                version: VersionPin::Latest,
            },
        }],
        updated_at: 2,
    };
    ctrl.upsert_capability_binding(binding.clone());
    let bind_req = ctrl
        .drain_requests()
        .into_iter()
        .find(|r| matches!(r, IpcRequest::CapabilityBindingUpsert(_)))
        .unwrap();
    assert_eq!(ctrl.capability_bindings.len(), 1);
    let btoast = ctrl.toast.as_ref().unwrap().text.clone();
    assert!(
        btoast.contains("code-review") && !btoast.contains("bind-proj-very-long-uuid"),
        "expected humanized binding toast without raw ID, got: {btoast}"
    );
    ctrl.apply_response(
        bind_req,
        IpcResponse::Error {
            code: "store_error".into(),
            message: "fail".into(),
        },
    );
    assert!(ctrl.capability_bindings.is_empty());

    // 4. Draft preservation: Error keeps task_title/task_description/task_spec_key; TaskUpsert success clears all three.
    ctrl.drafts.task_title = "Keep me".into();
    ctrl.drafts.task_description = "Keep details".into();
    ctrl.drafts.task_spec_key = "spec/keep-me".into();
    ctrl.apply_response(
        IpcRequest::TaskUpsert(swarmoo_core::TaskSpec {
            id: None,
            project_id: "proj-1".into(),
            swarm_id: None,
            title: "Keep me".into(),
            description: "Keep details".into(),
            deps: vec![],
            lane: RiskLane::Full,
            execution_mode: TaskExecutionMode::Race,
            scope: None,
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: Some("spec/keep-me".into()),
            race_engines: vec![],
            assignee_bot_id: None,
            actor_id: Some("human".into()),
            branch: None,
            status: None,
        }),
        IpcResponse::Error {
            code: "race_requires_git_repo_with_head".into(),
            message: "not a git repo".into(),
        },
    );
    assert_eq!(ctrl.drafts.task_title, "Keep me");
    assert_eq!(ctrl.drafts.task_description, "Keep details");
    assert_eq!(ctrl.drafts.task_spec_key, "spec/keep-me");

    ctrl.apply_response(
        IpcRequest::TaskUpsert(swarmoo_core::TaskSpec {
            id: Some("t-ok".into()),
            project_id: "proj-1".into(),
            swarm_id: None,
            title: "Keep me".into(),
            description: "Keep details".into(),
            deps: vec![],
            lane: RiskLane::Standard,
            execution_mode: TaskExecutionMode::Single,
            scope: None,
            write_allowlist: vec![],
            scenarios: vec![],
            prompt_override: None,
            skill_ops: vec![],
            ratchets: vec![],
            spec_key: Some("spec/keep-me".into()),
            race_engines: vec![],
            assignee_bot_id: None,
            actor_id: Some("human".into()),
            branch: None,
            status: None,
        }),
        IpcResponse::Task(make_task("t-ok", "Keep me", TaskStatus::Pending)),
    );
    assert!(ctrl.drafts.task_title.is_empty());
    assert!(ctrl.drafts.task_description.is_empty());
    assert!(ctrl.drafts.task_spec_key.is_empty());

    // Saving a Builtin asset normalizes target layer to Global (builtin is immutable).
    ctrl.save_capability(
        swarmoo_core::CapabilityKind::Skill,
        "tdd-seam",
        AssetLayer::Builtin,
        "---\nname: tdd-seam\n---\nbody\n",
        None,
    );
    let save_req = ctrl
        .drain_requests()
        .into_iter()
        .find(|r| matches!(r, IpcRequest::CapabilitySave { .. }))
        .unwrap();
    assert!(
        matches!(
            save_req,
            IpcRequest::CapabilitySave {
                layer: AssetLayer::Global,
                ..
            }
        ),
        "save_capability must never send AssetLayer::Builtin: {save_req:?}"
    );

    // 5. Cold-start 0-project snapshot + WorkspaceChanged preload capabilities.
    ctrl.apply_snapshot(WorkspaceSnapshot::default());
    let snap_reqs = ctrl.drain_requests();
    assert!(
        snap_reqs.iter().any(|r| matches!(r, IpcRequest::CapabilityList { .. })),
        "0-project cold start must preload capabilities for Cmd+K"
    );
    ctrl.apply_event(IpcEvent::WorkspaceChanged);
    let ev_reqs = ctrl.drain_requests();
    assert!(ev_reqs.iter().any(|r| matches!(r, IpcRequest::GetSnapshot)));
    assert!(ev_reqs.iter().any(|r| matches!(r, IpcRequest::CapabilityList { .. })));
    let _ = (AssetLayer::Global, BotRole::Worker);
}

#[test]
fn r2a_task_delete_toast_compact_defaults_sidebar_budget_and_collapsed_rail() {
    use swarmoo_gui::app::{collapsed_rail_tab_active, sidebar_project_scroll_max_height};
    use swarmoo_gui::controller::NavTab;

    let mut ctrl = GuiController::new();
    ctrl.locale = Locale::En;
    assert!(!ctrl.cap_import_open);
    assert!(!ctrl.cap_compact_bindings_open);

    // Raw daemon ack for TaskDelete must be humanized (no deleted_task:task-... UUID).
    ctrl.apply_response(
        IpcRequest::TaskDelete {
            task_id: "task-3cf091d8eab348e2aa08c5196685a95c".into(),
        },
        IpcResponse::Ack {
            message: "deleted_task:task-3cf091d8eab348e2aa08c5196685a95c".into(),
        },
    );
    assert_eq!(ctrl.toast.as_ref().unwrap().text, "Task deleted");

    ctrl.locale = Locale::Zh;
    ctrl.apply_response(
        IpcRequest::TaskDelete {
            task_id: "task-1".into(),
        },
        IpcResponse::Ack {
            message: "deleted_task:task-1".into(),
        },
    );
    assert_eq!(ctrl.toast.as_ref().unwrap().text, "任务已删除");

    // Collapsed rail must NOT highlight disabled workspace tabs (Bots/Tasks/Chat) when 0 projects exist.
    assert!(!collapsed_rail_tab_active(NavTab::Bots, NavTab::Bots, false));
    assert!(!collapsed_rail_tab_active(NavTab::Kanban, NavTab::Kanban, false));
    assert!(!collapsed_rail_tab_active(NavTab::Chat, NavTab::Chat, false));
    assert!(collapsed_rail_tab_active(NavTab::Projects, NavTab::Projects, false));
    assert!(collapsed_rail_tab_active(NavTab::Bots, NavTab::Bots, true));

    // At 700px window height (~520px sidebar remaining), scroll max_height leaves room for lower sections.
    let max_h = sidebar_project_scroll_max_height(520.0, 290.0);
    assert!(max_h <= 230.0 && max_h >= 96.0, "unexpected max_h={max_h}");
    assert!(max_h + 290.0 <= 520.0);
}
