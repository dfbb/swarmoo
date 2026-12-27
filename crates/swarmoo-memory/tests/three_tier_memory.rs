use std::fs;

use serde_json::json;
use swarmoo_core::{
    AssetLayer, BotRole, ChatMessage, EnforcedRunPolicy, EngineKind, JrpgTheme, MemoryTier,
    ModelSlot, PRIORITY_WORKER, Project, ResolvedCapabilityBundle, ResolvedSkillEntry, RiskLane,
    SafetyMode, SkillActivationMode,
};
use swarmoo_memory::{
    BundleHotMemoryInput, HOT_TOKEN_BUDGET, HotContextInput, compile_hot_context,
    compile_hot_context_from_store, compile_hot_memory, estimate_tokens, search_cold, search_warm,
};
use swarmoo_store::{CostLedgerEntry, MemoryEntry, SwarmooStore, project_namespace};
use tempfile::tempdir;

#[tokio::test]
async fn hot_tier_is_deterministic_capped_at_2500_tokens_and_excludes_raw_chat() {
    assert_eq!(HOT_TOKEN_BUDGET, 2_500);
    let input = HotContextInput {
        project_constraints: vec!["No SSH".into(), "Use SQLite WAL".into()],
        blackboard_pointers: vec!["project:p1/task/t1@v2".into()],
        role_card: "Role: Worker\nVerify with tests.".into(),
    };
    let out1 = compile_hot_context(&input, HOT_TOKEN_BUDGET);
    let out2 = compile_hot_context(&input, HOT_TOKEN_BUDGET);
    assert_eq!(out1, out2);
    assert!(out1.contains("No SSH"));
    assert!(out1.contains("project:p1/task/t1@v2"));
    assert!(out1.contains("Role: Worker"));
    assert!(estimate_tokens(&out1) <= HOT_TOKEN_BUDGET);

    // Oversized input must still stay strictly <= 2,500 tokens.
    let huge = HotContextInput {
        project_constraints: (0..200)
            .map(|i| format!("constraint-{i}: keep every module small and strictly bounded"))
            .collect(),
        blackboard_pointers: (0..200)
            .map(|i| format!("project:p1/task/very-long-canonical-task-identifier-{i}@v{i}"))
            .collect(),
        role_card: "Role: Reviewer\n".repeat(400),
    };
    let capped = compile_hot_context(&huge, 5000);
    assert!(estimate_tokens(&capped) <= HOT_TOKEN_BUDGET);

    // Store-backed compilation must include constraints + Blackboard pointers, NEVER raw chat logs.
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();
    store
        .upsert_project(Project {
            id: "p1".into(),
            name: "Alpha".into(),
            primary_repo_path: dir.path().to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: json!({"constraints": ["Zero telemetry", "Keep diffs minimal"]}),
        })
        .await
        .unwrap();
    store
        .cas_set_blackboard(&project_namespace("p1"), "task/t-9", 0, r#"{"ok":true}"#, "admin")
        .await
        .unwrap();
    store
        .append_chat_message(ChatMessage {
            id: "raw-1".into(),
            project_id: "p1".into(),
            channel_id: "main".into(),
            sender_bot_id: "worker-1".into(),
            priority: PRIORITY_WORKER,
            content: "LEAK_SENTINEL_RAW_CHAT_MESSAGE".into(),
            created_at: 1,
        })
        .await
        .unwrap();

    let hot = compile_hot_context_from_store(&store, "p1", "Role: Coder").unwrap();
    assert!(hot.contains("Zero telemetry"));
    assert!(hot.contains("project:p1/task/t-9@v1"));
    assert!(hot.contains("Role: Coder"));
    assert!(!hot.contains("LEAK_SENTINEL_RAW_CHAT_MESSAGE"));
    assert!(estimate_tokens(&hot) <= HOT_TOKEN_BUDGET);
}

#[tokio::test]
async fn warm_tier_retrieves_fts5_blackboard_and_repo_truth_docs_safely() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("docs/adr")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("docs/SPEC.md"),
        "Architecture decision: use quantum-cas-token for Blackboard locking.\n",
    )
    .unwrap();
    fs::write(
        repo.join("docs/adr/001-notes.md"),
        "NOTES: retry backoff uses exponential schedule.\n",
    )
    .unwrap();
    // Non-truth file should be ignored by Warm Repo-as-Truth scan.
    fs::write(repo.join("src/main.rs"), "// quantum-cas-token\n").unwrap();

    store
        .upsert_memory_entry(MemoryEntry {
            id: "w-1".into(),
            project_id: "p1".into(),
            tier: MemoryTier::Warm,
            ref_key: "mem/cas".into(),
            content: "quantum-cas-token protects concurrent Blackboard writes".into(),
            created_at: 10,
        })
        .await
        .unwrap();
    store
        .cas_set_blackboard(
            &project_namespace("p1"),
            "design/locking",
            0,
            r#"{"token":"quantum-cas-token"}"#,
            "admin",
        )
        .await
        .unwrap();

    // Operator-heavy FTS5 query must never error.
    let _ = search_warm(&store, "p1", &repo, r#"foo:bar -baz * OR AND NOT "unclosed"#, 10)
        .expect("warm search with operators must not error");

    let hits = search_warm(&store, "p1", &repo, "quantum-cas-token", 10).unwrap();
    assert!(hits.iter().any(|h| h.id == "w-1" && h.tier == MemoryTier::Warm));
    assert!(hits.iter().any(|h| h.ref_key.contains("design/locking@v1")));
    assert!(hits.iter().any(|h| h.ref_key.ends_with("SPEC.md")));
    assert!(!hits.iter().any(|h| h.ref_key.ends_with("main.rs")));
}

#[tokio::test]
async fn cold_tier_recalls_bounded_snippets_from_chat_audit_and_transcripts() {
    let dir = tempdir().unwrap();
    let store = SwarmooStore::open(dir.path().join("swarmoo.db")).unwrap();

    let long_tail = "x".repeat(400);
    store
        .append_chat_message(ChatMessage {
            id: "chat-cold".into(),
            project_id: "p1".into(),
            channel_id: "swarm:t1".into(),
            sender_bot_id: "bot-1".into(),
            priority: PRIORITY_WORKER,
            content: format!("archivedneedle discussion {long_tail}"),
            created_at: 100,
        })
        .await
        .unwrap();
    store
        .record_cost(CostLedgerEntry {
            id: "audit-cold".into(),
            project_id: "p1".into(),
            bot_id: "bot-1".into(),
            role: BotRole::Worker,
            engine: EngineKind::Codex,
            model_slot: ModelSlot::Coder,
            duration_ms: 900,
            turns: 2,
            est_usage_json: "{}".into(),
            reason: format!("circuit_breaker:archivedneedle {long_tail}"),
            created_at: 101,
        })
        .await
        .unwrap();
    store
        .upsert_memory_entry(MemoryEntry {
            id: "tr-cold".into(),
            project_id: "p1".into(),
            tier: MemoryTier::Cold,
            ref_key: "transcript/worker-1".into(),
            content: format!("finished transcript with archivedneedle {long_tail}"),
            created_at: 102,
        })
        .await
        .unwrap();

    let hits = search_cold(&store, "p1", "archivedneedle", 2, 80).unwrap();
    assert_eq!(hits.len(), 2);
    for hit in &hits {
        assert_eq!(hit.tier, MemoryTier::Cold);
        assert!(hit.snippet.chars().count() <= 80);
    }

    let all_three = search_cold(&store, "p1", "archivedneedle", 10, 120).unwrap();
    assert_eq!(all_three.len(), 3);
    assert!(all_three.iter().any(|h| h.ref_key.contains("transcript/worker-1")));
    assert!(all_three.iter().any(|h| h.ref_key.contains("chat/")));
    assert!(all_three.iter().any(|h| h.ref_key.contains("audit/")));

    // Empty / punctuation-only queries return empty without scanning everything.
    assert!(search_cold(&store, "p1", "   ***  ", 10, 80).unwrap().is_empty());
}

#[test]
fn bundle_hot_memory_truncates_large_always_skills_without_starving_on_demand_index() {
    let huge_always_body = (0..600)
        .map(|i| format!("rule-{i}: always keep invariants verified before completion"))
        .collect::<Vec<_>>()
        .join("\n");

    let bundle = ResolvedCapabilityBundle {
        bundle_hash: "a".repeat(64),
        prompt_id: "worker".into(),
        prompt_version: 2,
        prompt_layer: AssetLayer::Global,
        prompt_body: "# Worker\nDeliver minimal tested slices.".into(),
        always_skills: vec![ResolvedSkillEntry {
            id: "huge-always".into(),
            layer: AssetLayer::Project,
            version: 1,
            mode: SkillActivationMode::Always,
            description: "Huge always-on playbook".into(),
            stripped_body: huge_always_body,
            root_dir: None,
        }],
        on_demand_skills: vec![
            ResolvedSkillEntry {
                id: "check-changed".into(),
                layer: AssetLayer::Builtin,
                version: 1,
                mode: SkillActivationMode::OnDemand,
                description: "Run scoped checks for changed files and dependent callers.".into(),
                stripped_body: "unused body".into(),
                root_dir: None,
            },
            ResolvedSkillEntry {
                id: "deslop".into(),
                layer: AssetLayer::Builtin,
                version: 1,
                mode: SkillActivationMode::OnDemand,
                description: "Strip redundant comments, speculative abstractions, and dead code."
                    .into(),
                stripped_body: "unused body".into(),
                root_dir: None,
            },
        ],
        effective_lane: RiskLane::Standard,
        ratchets: vec![],
        policy: EnforcedRunPolicy {
            model_slot: ModelSlot::Coder,
            read_only: false,
            allowed_swarmoo_tools: vec!["skill_list".into(), "skill_read".into()],
        },
    };

    let compiled = compile_hot_memory(
        &BundleHotMemoryInput {
            bundle: &bundle,
            assignment_lines: vec!["task: t-101 (lane=standard, scope=capabilities)".into()],
            project_constraints: vec!["Zero store coupling in capabilities".into()],
            blackboard_pointers: vec!["project:p1/spec/skills@v3".into()],
        },
        HOT_TOKEN_BUDGET,
    );

    assert!(estimate_tokens(&compiled) <= HOT_TOKEN_BUDGET);
    assert!(compiled.contains("## Role Prompt"));
    assert!(compiled.contains("Deliver minimal tested slices."));
    assert!(compiled.contains("## Assignment & Project Constraints"));
    assert!(compiled.contains("task: t-101"));
    assert!(compiled.contains("Zero store coupling in capabilities"));
    assert!(compiled.contains("call skill_read(skill_id=\"huge-always\") for full instructions"));
    assert!(compiled.contains(
        "- check-changed@v1: Run scoped checks for changed files and dependent callers. -> pull via skill_read(skill_id=\"check-changed\")"
    ));
    assert!(compiled.contains(
        "- deslop@v1: Strip redundant comments, speculative abstractions, and dead code. -> pull via skill_read(skill_id=\"deslop\")"
    ));
    assert!(compiled.contains("project:p1/spec/skills@v3"));
    assert!(!compiled.starts_with("---"));
    assert!(!compiled.contains("default_mode:"));
}
