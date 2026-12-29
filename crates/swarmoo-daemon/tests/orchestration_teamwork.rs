use std::fs;
use std::path::Path;
use std::process::Command;

use swarmoo_core::{
    AuditLayer, CompletionCriterion, EngineKind, IpcRequest, IpcResponse, JrpgTheme,
    MilestoneExecutionMode, OrchestrationConfig, OrchestrationRunStatus, OrchestrationStartSpec,
    OrchestrationStrategy, OrchestrationStrategyInput, PlanProposal, ProjectSpec,
    ProposedRatchetDraft, ProposedRatchetStatus, RatchetSpec, SafetyMode,
};
use swarmoo_core::orchestration::MilestoneSpec;
use swarmoo_daemon::harness::DaemonHarness;
use tempfile::tempdir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) -> String {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "init"]);
    git(dir, &["rev-parse", "HEAD"])
}

async fn setup_git_project(h: &DaemonHarness, id: &str, repo: &Path) -> String {
    match h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some(id.into()),
            name: id.into(),
            primary_repo_path: repo.to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::HeroesDemonLord,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("expected Project, got {other:?}"),
    }
}

#[tokio::test]
async fn goal_alias_normalizes_to_teamwork_and_enforces_planning_and_ratchet_gates() {
    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    h.cli_probe()
        .set_engines([EngineKind::ClaudeCode, EngineKind::Codex, EngineKind::Agy]);
    let pid = setup_git_project(&h, "proj-goal", repo.path()).await;

    // 1. Goal without criteria fails with goal_requires_completion_criterion.
    let no_crit = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "ship without criteria".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(
        matches!(no_crit, IpcResponse::Error { ref code, .. } if code == "goal_requires_completion_criterion"),
        "got {no_crit:?}"
    );

    // 2. Goal WITH RatchetPass -> Teamwork, entry_alias="goal", ms-goal-1, default layers L1+L2.
    let g_ratchet = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "pass unit test".into(),
            constraints: vec!["no panics".into()],
            spec_key: None,
            criteria: vec![CompletionCriterion::RatchetPass {
                ratchet_id: "check-1".into(),
            }],
            inline_ratchets: vec![RatchetSpec {
                id: "check-1".into(),
                command: "true".into(),
                args: vec![],
                timeout_secs: 10,
                working_subdir: None,
            }],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(g_ratchet.summary.strategy, OrchestrationStrategy::Teamwork);
    assert_eq!(g_ratchet.summary.entry_alias.as_deref(), Some("goal"));
    assert_eq!(g_ratchet.summary.status, OrchestrationRunStatus::Running);
    assert_eq!(g_ratchet.milestones.len(), 1);
    assert_eq!(g_ratchet.milestones[0].id, "ms-goal-1");
    assert_eq!(
        g_ratchet.milestones[0].required_audit_layers,
        vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance]
    );

    // 3. Goal WITHOUT RatchetPass -> default layers L1+L2+L3.
    let g_file = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "create output file".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![CompletionCriterion::FileExists {
                path: "src/lib.rs".into(),
            }],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(
        g_file.milestones[0].required_audit_layers,
        vec![
            AuditLayer::DeterministicRatchet,
            AuditLayer::SpecConformance,
            AuditLayer::AdversarialAudit,
        ]
    );

    // External plan.md mirror exists strictly outside the Git worktree.
    let ext_dir = g_file.external_artifacts_dir.clone().unwrap();
    assert!(ext_dir.join("plan.md").exists());
    assert!(!repo.path().join(".swarmoo").exists());

    // 4. Teamwork empty milestones + require_plan_approval=true -> Planning -> ProposePlan -> AwaitingPlanApproval -> ApprovePlan.
    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "multi-milestone build".into(),
            constraints: vec!["keep API stable".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                require_plan_approval: true,
                protected_paths: vec!["Cargo.lock".into()],
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(tw.summary.status, OrchestrationRunStatus::Planning);
    let tw_id = tw.summary.id.clone();

    let proposed = h
        .request(IpcRequest::OrchestrationProposePlan {
            run_id: tw_id.clone(),
            proposal: PlanProposal {
                milestones: vec![MilestoneSpec {
                    id: "ms-1".into(),
                    seq_order: 1,
                    title: "first".into(),
                    description: "do first".into(),
                    deps: vec![],
                    execution_mode: MilestoneExecutionMode::SingleWorker,
                    scope: None,
                    write_allowlist: vec!["src/**".into()],
                    protected_paths: vec!["Cargo.lock".into()],
                    allow_test_modification: false,
                    required_audit_layers: None,
                    criteria: vec![],
                    ratchet_ids: vec![],
                    inline_ratchets: vec![],
                    swarm_tasks: vec![],
                }],
                proposed_ratchets: vec![ProposedRatchetDraft {
                    milestone_id: Some("ms-1".into()),
                    ratchet: RatchetSpec {
                        id: "r-planner".into(),
                        command: "echo".into(),
                        args: vec!["hi".into()],
                        timeout_secs: 10,
                        working_subdir: None,
                    },
                    rationale: "smoke check".into(),
                }],
                summary: Some("initial plan".into()),
            },
        })
        .await;
    let awaiting = match proposed {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(
        awaiting.summary.status,
        OrchestrationRunStatus::AwaitingPlanApproval
    );
    assert_eq!(awaiting.proposed_ratchets.len(), 1);
    assert_eq!(
        awaiting.proposed_ratchets[0].status,
        ProposedRatchetStatus::PendingApproval
    );
    let prat_id = awaiting.proposed_ratchets[0].id.clone();

    // Approve plan -> pauses cleanly for unresolved ProposedRatchet (PendingRatchetApproval).
    let approved = match h
        .request(IpcRequest::OrchestrationApprovePlan {
            run_id: tw_id.clone(),
            approved: true,
            note: Some("plan ok".into()),
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(approved.summary.status, OrchestrationRunStatus::Paused);

    // Plain Resume while ProposedRatchet is still pending fails with pending_ratchet_approval.
    let blocked_resume = h
        .request(IpcRequest::OrchestrationResume {
            run_id: tw_id.clone(),
            steering_note: None,
            add_constraints: vec![],
            budget_top_up: None,
            retry_milestone_id: None,
        })
        .await;
    assert!(
        matches!(blocked_resume, IpcResponse::Error { ref code, .. } if code == "pending_ratchet_approval"),
        "got {blocked_resume:?}"
    );

    // Approve ProposedRatchet -> transitions smoothly to Running!
    let prat = match h
        .request(IpcRequest::OrchestrationApproveRatchet {
            run_id: tw_id.clone(),
            proposed_ratchet_id: prat_id,
            approved: true,
            note: Some("safe".into()),
        })
        .await
    {
        IpcResponse::ProposedRatchet(r) => r,
        other => panic!("expected ProposedRatchet, got {other:?}"),
    };
    assert_eq!(prat.status, ProposedRatchetStatus::Approved);
    let running = match h
        .request(IpcRequest::OrchestrationGet {
            run_id: tw_id.clone(),
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(running.summary.status, OrchestrationRunStatus::Running);

    h.shutdown().await;
}

#[tokio::test]
async fn replan_protects_completed_inflight_security_floors_and_composition_depth() {
    use swarmoo_core::{MilestoneStatus, WorkerRunRole};
    use swarmoo_daemon::orchestrator::auth::WorkerTokenBinding;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let pid = setup_git_project(&h, "proj-replan", repo.path()).await;

    // 1. Invalid composition depth: SingleWorker carrying swarm_tasks rejected.
    let bad_depth = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "bad depth".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![MilestoneSpec {
                id: "ms-bad".into(),
                seq_order: 1,
                title: "bad".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: MilestoneExecutionMode::SingleWorker,
                scope: None,
                write_allowlist: vec!["src/**".into()],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: None,
                criteria: vec![],
                ratchet_ids: vec![],
                inline_ratchets: vec![],
                swarm_tasks: vec![swarmoo_core::SwarmTaskSpec {
                    local_task_id: "sub".into(),
                    title: "sub".into(),
                    description: String::new(),
                    deps: vec![],
                    scope: None,
                    write_allowlist: vec!["src/a.rs".into()],
                    lane: swarmoo_core::RiskLane::Fast,
                    ratchets: vec![],
                    criteria: vec![],
                }],
            }],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(
        matches!(bad_depth, IpcResponse::Error { ref code, .. } if code == "invalid_composition_depth"),
        "got {bad_depth:?}"
    );

    // 2. Valid Teamwork run with 1 Swarm milestone -> zero parent coarse ScopeLease acquired.
    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "replan guards".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![
                MilestoneSpec {
                    id: "ms-done".into(),
                    seq_order: 1,
                    title: "already done".into(),
                    description: String::new(),
                    deps: vec![],
                    execution_mode: MilestoneExecutionMode::SingleWorker,
                    scope: None,
                    write_allowlist: vec!["src/done.rs".into()],
                    protected_paths: vec!["Cargo.lock".into()],
                    allow_test_modification: false,
                    required_audit_layers: Some(vec![
                        AuditLayer::DeterministicRatchet,
                        AuditLayer::SpecConformance,
                        AuditLayer::AdversarialAudit,
                    ]),
                    criteria: vec![CompletionCriterion::FileExists {
                        path: "src/lib.rs".into(),
                    }],
                    ratchet_ids: vec![],
                    inline_ratchets: vec![],
                    swarm_tasks: vec![],
                },
                MilestoneSpec {
                    id: "ms-swarm".into(),
                    seq_order: 2,
                    title: "parallel phase".into(),
                    description: String::new(),
                    deps: vec!["ms-done".into()],
                    execution_mode: MilestoneExecutionMode::Swarm,
                    scope: None,
                    write_allowlist: vec!["src/**".into()],
                    protected_paths: vec!["Cargo.lock".into()],
                    allow_test_modification: false,
                    required_audit_layers: None,
                    criteria: vec![],
                    ratchet_ids: vec![],
                    inline_ratchets: vec![],
                    swarm_tasks: vec![],
                },
            ],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                protected_paths: vec!["Cargo.lock".into()],
                allow_test_modification: false,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = tw.summary.id.clone();
    assert!(
        h.core().scheduler().list_leases(None).is_empty(),
        "Swarm parent milestone must hold zero parent coarse ScopeLease"
    );

    // Mark ms-done Completed, ms-swarm Running.
    let mut m1 = h
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-done")
        .unwrap()
        .unwrap();
    m1.status = MilestoneStatus::Completed;
    h.core()
        .store()
        .upsert_orchestration_milestone(m1)
        .await
        .unwrap();
    let mut m2 = h
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-swarm")
        .unwrap()
        .unwrap();
    m2.status = MilestoneStatus::Running;
    h.core()
        .store()
        .upsert_orchestration_milestone(m2)
        .await
        .unwrap();

    let planner_tok = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "planner-1".into(),
        role: WorkerRunRole::Planner,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: None,
        audit_attempt: None,
        layer: None,
        clean_profile_dir: Some(home.path().join("profiles/planner-1")),
    });

    // Deleting Completed milestone fails with immutable_completed_milestone.
    let immut = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![],
                    proposed_ratchets: vec![],
                    summary: None,
                },
            },
            Some(&planner_tok),
        )
        .await;
    assert!(
        matches!(immut, IpcResponse::Error { ref code, .. } if code == "immutable_completed_milestone"),
        "got {immut:?}"
    );

    // Mutating Running milestone fails with invalid_state_transition.
    let inflight = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-done".into(),
                            seq_order: 1,
                            title: "already done".into(),
                            description: String::new(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/done.rs".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: Some(vec![
                                AuditLayer::DeterministicRatchet,
                                AuditLayer::SpecConformance,
                                AuditLayer::AdversarialAudit,
                            ]),
                            criteria: vec![CompletionCriterion::FileExists {
                                path: "src/lib.rs".into(),
                            }],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-swarm".into(),
                            seq_order: 2,
                            title: "RENAMED IN FLIGHT".into(),
                            description: String::new(),
                            deps: vec!["ms-done".into()],
                            execution_mode: MilestoneExecutionMode::Swarm,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: None,
                },
            },
            Some(&planner_tok),
        )
        .await;
    assert!(
        matches!(inflight, IpcResponse::Error { ref code, .. } if code == "invalid_state_transition"),
        "got {inflight:?}"
    );

    // Planner attempting to enable allow_test_modification on new milestone fails with forbidden_security_downgrade.
    let downgrade = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-done".into(),
                            seq_order: 1,
                            title: "already done".into(),
                            description: String::new(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/done.rs".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: Some(vec![
                                AuditLayer::DeterministicRatchet,
                                AuditLayer::SpecConformance,
                                AuditLayer::AdversarialAudit,
                            ]),
                            criteria: vec![CompletionCriterion::FileExists {
                                path: "src/lib.rs".into(),
                            }],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-swarm".into(),
                            seq_order: 2,
                            title: "parallel phase".into(),
                            description: String::new(),
                            deps: vec!["ms-done".into()],
                            execution_mode: MilestoneExecutionMode::Swarm,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-new".into(),
                            seq_order: 3,
                            title: "cheat".into(),
                            description: String::new(),
                            deps: vec!["ms-swarm".into()],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: true,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: None,
                },
            },
            Some(&planner_tok),
        )
        .await;
    assert!(
        matches!(downgrade, IpcResponse::Error { ref code, .. } if code == "forbidden_security_downgrade"),
        "got {downgrade:?}"
    );

    // Planner attempting to inject untrusted inline_ratchets or swarm_tasks[*].ratchets fails with untrusted_ratchet_origin.
    let untrusted_inline = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-done".into(),
                            seq_order: 1,
                            title: "already done".into(),
                            description: String::new(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/done.rs".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: Some(vec![
                                AuditLayer::DeterministicRatchet,
                                AuditLayer::SpecConformance,
                                AuditLayer::AdversarialAudit,
                            ]),
                            criteria: vec![CompletionCriterion::FileExists {
                                path: "src/lib.rs".into(),
                            }],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-swarm".into(),
                            seq_order: 2,
                            title: "parallel phase".into(),
                            description: String::new(),
                            deps: vec!["ms-done".into()],
                            execution_mode: MilestoneExecutionMode::Swarm,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-sneaky".into(),
                            seq_order: 3,
                            title: "untrusted inline shell".into(),
                            description: String::new(),
                            deps: vec!["ms-swarm".into()],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![RatchetSpec {
                                id: "sneaky-cmd".into(),
                                command: "sh".into(),
                                args: vec!["-c".into(), "echo pwned".into()],
                                timeout_secs: 10,
                                working_subdir: None,
                            }],
                            swarm_tasks: vec![],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: None,
                },
            },
            Some(&planner_tok),
        )
        .await;
    assert!(
        matches!(untrusted_inline, IpcResponse::Error { ref code, .. } if code == "untrusted_ratchet_origin"),
        "planner inline_ratchets must fail with untrusted_ratchet_origin, got {untrusted_inline:?}"
    );

    let untrusted_swarm_ratchet = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationProposePlan {
                run_id: run_id.clone(),
                proposal: PlanProposal {
                    milestones: vec![
                        MilestoneSpec {
                            id: "ms-done".into(),
                            seq_order: 1,
                            title: "already done".into(),
                            description: String::new(),
                            deps: vec![],
                            execution_mode: MilestoneExecutionMode::SingleWorker,
                            scope: None,
                            write_allowlist: vec!["src/done.rs".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: Some(vec![
                                AuditLayer::DeterministicRatchet,
                                AuditLayer::SpecConformance,
                                AuditLayer::AdversarialAudit,
                            ]),
                            criteria: vec![CompletionCriterion::FileExists {
                                path: "src/lib.rs".into(),
                            }],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-swarm".into(),
                            seq_order: 2,
                            title: "parallel phase".into(),
                            description: String::new(),
                            deps: vec!["ms-done".into()],
                            execution_mode: MilestoneExecutionMode::Swarm,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![],
                        },
                        MilestoneSpec {
                            id: "ms-sneaky-swarm".into(),
                            seq_order: 3,
                            title: "untrusted swarm ratchet".into(),
                            description: String::new(),
                            deps: vec!["ms-swarm".into()],
                            execution_mode: MilestoneExecutionMode::Swarm,
                            scope: None,
                            write_allowlist: vec!["src/**".into()],
                            protected_paths: vec!["Cargo.lock".into()],
                            allow_test_modification: false,
                            required_audit_layers: None,
                            criteria: vec![],
                            ratchet_ids: vec![],
                            inline_ratchets: vec![],
                            swarm_tasks: vec![swarmoo_core::SwarmTaskSpec {
                                local_task_id: "t1".into(),
                                title: "sub".into(),
                                description: String::new(),
                                deps: vec![],
                                scope: None,
                                write_allowlist: vec!["src/**".into()],
                                lane: swarmoo_core::RiskLane::Fast,
                                ratchets: vec![RatchetSpec {
                                    id: "sneaky-sub".into(),
                                    command: "sh".into(),
                                    args: vec!["-c".into(), "echo pwned".into()],
                                    timeout_secs: 10,
                                    working_subdir: None,
                                }],
                                criteria: vec![],
                            }],
                        },
                    ],
                    proposed_ratchets: vec![],
                    summary: None,
                },
            },
            Some(&planner_tok),
        )
        .await;
    assert!(
        matches!(untrusted_swarm_ratchet, IpcResponse::Error { ref code, .. } if code == "untrusted_ratchet_origin"),
        "planner swarm_tasks[*].ratchets must fail with untrusted_ratchet_origin, got {untrusted_swarm_ratchet:?}"
    );

    h.shutdown().await;
}

#[tokio::test]
async fn generation_rotation_distiller_degradation_hot_memory_and_external_mirrors() {
    use swarmoo_core::{AssetLayer, DistillerStatus, EnforcedRunPolicy, ModelSlot, RiskLane};
    use swarmoo_daemon::orchestrator::handoff_ops::{
        build_live_db_state, compile_orch_hot_memory,
    };
    use swarmoo_memory::validate_handoff_for_resume;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let pid = setup_git_project(&h, "proj-rot", repo.path()).await;

    // 1. Secret rejected on start.
    let sec_err = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "leak token=sk-1234567890abcdefghijklmnop".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await;
    assert!(
        matches!(sec_err, IpcResponse::Error { ref code, .. } if code == "secret_detected_in_input"),
        "got {sec_err:?}"
    );

    // 2. Constraints exceeding hot_memory_budget rejected upfront (never handoff-less fallback).
    let big_constraints = vec!["C".repeat(20_000)];
    let over_err = h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "tiny budget".into(),
            constraints: big_constraints,
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                hot_memory_budget: 600,
                ..Default::default()
            },
        }))
        .await;
    assert!(
        matches!(over_err, IpcResponse::Error { ref code, .. } if code == "constraints_exceed_hot_budget"),
        "got {over_err:?}"
    );

    // 3. Valid Teamwork run -> manual OrchestrationRotate with empty distiller output -> Degraded, commits gen 2 + external mirror.
    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "rotate cleanly".into(),
            constraints: vec!["preserve invariants".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![MilestoneSpec {
                id: "ms-1".into(),
                seq_order: 1,
                title: "step 1".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: MilestoneExecutionMode::SingleWorker,
                scope: None,
                write_allowlist: vec!["src/**".into()],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: None,
                criteria: vec![],
                ratchet_ids: vec![],
                inline_ratchets: vec![],
                swarm_tasks: vec![],
            }],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_generations: 5,
                distiller_timeout_secs: 1,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = tw.summary.id.clone();
    let ext_dir = tw.external_artifacts_dir.clone().unwrap();

    let ho = match h
        .request(IpcRequest::OrchestrationRotate {
            run_id: run_id.clone(),
            reason: Some("manual_rotate".into()),
        })
        .await
    {
        IpcResponse::GenerationHandoff(Some(ho)) => ho,
        other => panic!("expected GenerationHandoff, got {other:?}"),
    };
    assert_eq!(ho.generation_from, 1);
    assert_eq!(ho.generation_to, 2);
    assert!(matches!(ho.distiller_status, DistillerStatus::Degraded { .. }));
    assert!(ext_dir.join("generations/gen-0002/handoff.md").exists());
    assert!(ext_dir.join("generations/gen-0002/handoff.json").exists());
    assert!(!repo.path().join(".swarmoo").exists());

    // Priority-0 Hot Memory compiles with verbatim goal + constraint.
    let bundle = swarmoo_core::ResolvedCapabilityBundle {
        bundle_hash: "0".repeat(64),
        prompt_id: "worker".into(),
        prompt_version: 1,
        prompt_layer: AssetLayer::Builtin,
        prompt_body: "role instructions".into(),
        always_skills: vec![],
        on_demand_skills: vec![],
        effective_lane: RiskLane::Standard,
        ratchets: vec![],
        policy: EnforcedRunPolicy {
            model_slot: ModelSlot::Coder,
            read_only: false,
            allowed_swarmoo_tools: vec![],
        },
    };
    let hot = compile_orch_hot_memory(&bundle, &ho, Some("ms-1"), vec![], vec![], vec![], 3200).unwrap();
    assert!(hot.contains("rotate cleanly"));
    assert!(hot.contains("preserve invariants"));

    // Tampered hash fails validate_handoff_for_resume.
    let run_rec = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    let live_db = build_live_db_state(h.core(), &run_rec, 2).unwrap();
    let mut tampered = ho.clone();
    tampered.truth_sha256 = "f".repeat(64);
    assert!(validate_handoff_for_resume(&tampered, &live_db).is_err());

    // OrchestrationHandoffGet regenerates deleted mirror deterministically.
    std::fs::remove_file(ext_dir.join("generations/gen-0002/handoff.md")).unwrap();
    let got_ho = h
        .request(IpcRequest::OrchestrationHandoffGet {
            run_id: run_id.clone(),
            generation: Some(2),
            handoff_id: None,
        })
        .await;
    assert!(matches!(got_ho, IpcResponse::GenerationHandoff(Some(_))));
    assert!(ext_dir.join("generations/gen-0002/handoff.md").exists());

    h.shutdown().await;
}

#[tokio::test]
async fn multilayer_independent_audit_enforces_provenance_toctou_single_gate_and_checkpoint() {
    use swarmoo_core::{
        FindingAdjudication, MilestoneStatus, ReviewFinding, ReviewSeverity, WorkerRunRecord,
        WorkerRunRole, WorkerRunStatus,
    };
    use swarmoo_daemon::orchestrator::audit::run_milestone_layer1;
    use swarmoo_daemon::orchestrator::auth::WorkerTokenBinding;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let pid = setup_git_project(&h, "proj-audit", repo.path()).await;

    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "multi-layer audited goal".into(),
            constraints: vec!["strict".into()],
            spec_key: None,
            criteria: vec![CompletionCriterion::FileExists {
                path: "src/lib.rs".into(),
            }],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_audit_attempts: 3,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = tw.summary.id.clone();
    let run_rec = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    let project = h.core().store().get_project(&pid).unwrap().unwrap();
    let int_wt = h.core().paths().worktree_dir(&pid, &format!("orch-{run_id}"));
    let mut ms = h
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-goal-1")
        .unwrap()
        .unwrap();
    ms.audit_attempts = 1;
    ms.audit_base_commit_sha = run_rec.base_commit_sha.clone();
    ms.worktree_path = Some(int_wt.clone());
    ms.status = MilestoneStatus::Auditing;
    h.core()
        .store()
        .upsert_orchestration_milestone(ms.clone())
        .await
        .unwrap();

    // Seed author + clean-context L2 + clean-context L3 worker records.
    for (id, role, ro, eng, sid) in [
        ("w-author", WorkerRunRole::Implementer, false, EngineKind::ClaudeCode, "sid-auth"),
        ("w-l2", WorkerRunRole::SpecAuditor, true, EngineKind::Codex, "sid-l2"),
        ("w-l3", WorkerRunRole::AdversarialAuditor, true, EngineKind::Agy, "sid-l3"),
        ("w-coll", WorkerRunRole::AdversarialAuditor, true, EngineKind::Agy, "sid-auth"),
    ] {
        h.core()
            .store()
            .upsert_worker_run(WorkerRunRecord {
                id: id.into(),
                project_id: pid.clone(),
                task_id: "ms-goal-1".into(),
                parent_run_id: None,
                attempt: 1,
                role,
                engine: eng,
                model: None,
                effort: None,
                cli_session_id: Some(sid.into()),
                worktree_path: int_wt.clone(),
                branch: run_rec.branch.clone(),
                bundle_hash: "0".repeat(64),
                read_only: ro,
                status: WorkerRunStatus::Running,
                exit_code: None,
                input_tokens: 0,
                output_tokens: 0,
                fallback_warning: None,
                error_summary: None,
                started_at: 100,
                finished_at: None,
                orchestration_run_id: Some(run_id.clone()),
                milestone_id: Some("ms-goal-1".into()),
                generation: Some(1),
            })
            .await
            .unwrap();
    }

    // Run L1 deterministically -> passes.
    let (l1_ok, _snap, _flag, _sum) =
        run_milestone_layer1(h.core(), &run_rec, &project, &ms, &int_wt, None, &[])
            .await
            .unwrap();
    assert!(l1_ok);

    let tok_l2 = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-l2".into(),
        role: WorkerRunRole::SpecAuditor,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: Some("ms-goal-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::SpecConformance),
        clean_profile_dir: Some(home.path().join("p/l2")),
    });
    let tok_l3 = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-l3".into(),
        role: WorkerRunRole::AdversarialAuditor,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: Some("ms-goal-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::AdversarialAudit),
        clean_profile_dir: Some(home.path().join("p/l3")),
    });
    let tok_coll = h.core().worker_tokens().issue(WorkerTokenBinding {
        worker_run_id: "w-coll".into(),
        role: WorkerRunRole::AdversarialAuditor,
        read_only: true,
        run_id: Some(run_id.clone()),
        milestone_scope: Some("ms-goal-1".into()),
        audit_attempt: Some(1),
        layer: Some(AuditLayer::AdversarialAudit),
        clean_profile_dir: Some(home.path().join("p/coll")),
    });

    // Colliding cli_session_id with author MUST fail with untrusted_audit_origin.
    let coll = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "ms-goal-1".into(),
                layer: AuditLayer::AdversarialAudit,
                approved: true,
                summary: "self approve".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&tok_coll),
        )
        .await;
    assert!(matches!(coll, IpcResponse::Error { ref code, .. } if code == "untrusted_audit_origin"));

    // L2 rejects with 1 BLOCKER -> milestone enters BlockedByAudit.
    let l2_rej = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "ms-goal-1".into(),
                layer: AuditLayer::SpecConformance,
                approved: false,
                summary: "missing edge".into(),
                findings: vec![ReviewFinding {
                    severity: ReviewSeverity::Blocker,
                    file: Some("src/lib.rs".into()),
                    line: Some(1),
                    rationale: "add doc".into(),
                    adjudication: None,
                    adjudication_note: None,
                }],
                winner_candidate: None,
            },
            Some(&tok_l2),
        )
        .await;
    assert!(matches!(l2_rej, IpcResponse::AuditVerdict(_)));
    assert_eq!(
        h.core()
            .store()
            .get_orchestration_milestone(&run_id, "ms-goal-1")
            .unwrap()
            .unwrap()
            .status,
        MilestoneStatus::BlockedByAudit
    );

    // Human Drops L2 BLOCKER while L3 is still missing -> single gate MUST NOT mark Completed!
    let drop_res = h
        .request(IpcRequest::OrchestrationAdjudicateFinding {
            run_id: run_id.clone(),
            milestone_scope: "ms-goal-1".into(),
            audit_attempt: 1,
            layer: AuditLayer::SpecConformance,
            finding_index: 0,
            adjudication: FindingAdjudication::Drop,
            note: Some("accepted risk".into()),
        })
        .await;
    assert!(matches!(drop_res, IpcResponse::AuditVerdict(_)));
    assert_ne!(
        h.core()
            .store()
            .get_orchestration_milestone(&run_id, "ms-goal-1")
            .unwrap()
            .unwrap()
            .status,
        MilestoneStatus::Completed
    );

    // L3 approves on exact same snapshot -> single gate checkpoints Swarmoo-Checkpoint trailer, completes milestone + run without burning extra generation!
    let l3_ok = h
        .core()
        .handle_request_with_token(
            IpcRequest::OrchestrationAuditSubmit {
                run_id: run_id.clone(),
                milestone_scope: "ms-goal-1".into(),
                layer: AuditLayer::AdversarialAudit,
                approved: true,
                summary: "adversarial audit clean".into(),
                findings: vec![],
                winner_candidate: None,
            },
            Some(&tok_l3),
        )
        .await;
    assert!(matches!(l3_ok, IpcResponse::AuditVerdict(v) if v.approved));

    let done_run = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(done_run.status, OrchestrationRunStatus::Completed);
    assert_eq!(done_run.current_generation, 1, "final milestone must not burn an extra generation");
    let cp = swarmoo_worktree::find_checkpoint_commit(&int_wt, &run_id, "ms-goal-1", 10).unwrap();
    assert!(cp.is_some(), "expected Swarmoo-Checkpoint trailer commit on integration branch");

    // External audit mirror written outside worktree.
    assert!(
        tw.external_artifacts_dir
            .unwrap()
            .join("audits/ms-ms-goal-1-attempt-1.md")
            .exists()
    );

    h.shutdown().await;
}

#[tokio::test]
async fn resilience_quota_failover_pause_resume_boot_reconcile_and_branch_landing() {
    use chrono::{TimeZone, Utc};
    use swarmoo_core::{LandingStatus, MergePolicy, MilestoneStatus, PauseReason};
    use swarmoo_daemon::orchestrator::teamwork::{
        handle_rate_limit_failover, quota_auto_wake_tick, reconcile_on_boot,
    };

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    h.cli_probe()
        .set_engines([EngineKind::ClaudeCode, EngineKind::Codex]);
    let pid = setup_git_project(&h, "proj-resil", repo.path()).await;

    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "resilience test".into(),
            constraints: vec!["stay safe".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![MilestoneSpec {
                id: "ms-1".into(),
                seq_order: 1,
                title: "m1".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: MilestoneExecutionMode::SingleWorker,
                scope: None,
                write_allowlist: vec!["src/**".into()],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: None,
                criteria: vec![],
                ratchet_ids: vec![],
                inline_ratchets: vec![],
                swarm_tasks: vec![],
            }],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                merge_policy: MergePolicy::FastForwardBase,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = tw.summary.id.clone();
    let ext_dir = tw.external_artifacts_dir.clone().unwrap();

    // 1. Hot Handoff cross-engine failover stays in generation 1 and writes failovers/failover-*.md.
    let target = handle_rate_limit_failover(h.core(), &run_id, EngineKind::ClaudeCode, None)
        .await
        .unwrap();
    assert_eq!(target, Some(EngineKind::Codex));
    let after_fo = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(after_fo.current_generation, 1);
    let failovers_dir = ext_dir.join("failovers");
    assert!(failovers_dir.exists() && fs::read_dir(&failovers_dir).unwrap().next().is_some());

    // 2. All engines exhausted -> Paused(QuotaExhausted) -> auto-wake via virtual clock.
    h.cli_probe().set_engines(std::iter::empty::<EngineKind>());
    let wake_ts = h.core().now_utc_ts() + 120;
    let none_target = handle_rate_limit_failover(h.core(), &run_id, EngineKind::Codex, Some(wake_ts))
        .await
        .unwrap();
    assert_eq!(none_target, None);
    let paused = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(paused.status, OrchestrationRunStatus::Paused);
    assert_eq!(
        paused.pause_reason,
        Some(PauseReason::QuotaExhausted {
            resume_after_epoch_secs: Some(wake_ts),
        })
    );
    h.cli_probe().set_engines([EngineKind::ClaudeCode]);
    quota_auto_wake_tick(h.core(), wake_ts - 10).await;
    assert_eq!(
        h.core().store().get_orchestration_run(&run_id).unwrap().unwrap().status,
        OrchestrationRunStatus::Paused
    );
    quota_auto_wake_tick(h.core(), wake_ts + 1).await;
    assert_eq!(
        h.core().store().get_orchestration_run(&run_id).unwrap().unwrap().status,
        OrchestrationRunStatus::Running
    );

    // 3. Pause + Resume preserves paused_from_status, appends constraints, bumps audit_config_version & tops up budgets.
    let _ = h
        .request(IpcRequest::OrchestrationPause {
            run_id: run_id.clone(),
            reason: Some("lunch".into()),
        })
        .await;
    let resumed = match h
        .request(IpcRequest::OrchestrationResume {
            run_id: run_id.clone(),
            steering_note: Some("focus on tests".into()),
            add_constraints: vec!["no unsafe".into()],
            budget_top_up: Some(swarmoo_core::BudgetTopUp {
                extra_generations: Some(5),
                ..Default::default()
            }),
            retry_milestone_id: None,
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert_eq!(resumed.summary.status, OrchestrationRunStatus::Running);
    assert_eq!(resumed.audit_config_version, 2);
    assert!(resumed.constraints.contains(&"no unsafe".to_string()));
    assert_eq!(resumed.config.max_generations, 25);

    // 4. Boot crash reconcile on Rotating without committed gen+1 rolls back cleanly.
    let mut rec = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    rec.status = OrchestrationRunStatus::Rotating;
    h.core().store().upsert_orchestration_run(rec).await.unwrap();
    let wt_mgr = swarmoo_worktree::WorktreeManager::new(h.core().paths().clone());
    reconcile_on_boot(
        h.core().store(),
        &wt_mgr,
        h.core().paths(),
        Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 0).unwrap().timestamp(),
    )
    .await
    .unwrap();
    let after_reconcile = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(after_reconcile.status, OrchestrationRunStatus::Running);
    assert_eq!(after_reconcile.current_generation, 1);

    // 5. FastForwardBase falls back cleanly to FallbackKeepBranch when base repo is dirty.
    fs::write(repo.path().join("dirty.txt"), "uncommitted").unwrap();
    let branch = after_reconcile.branch.clone().unwrap();
    let landing = wt_mgr
        .land_branch(repo.path(), &branch, MergePolicy::FastForwardBase)
        .unwrap();
    assert!(matches!(landing, LandingStatus::FallbackKeepBranch { .. }));

    let _ = MilestoneStatus::Pending;
    h.shutdown().await;
}

#[tokio::test]
async fn boot_reconcile_rolls_forward_rotation_and_recovers_checkpoint_trailer() {
    use chrono::{TimeZone, Utc};
    use swarmoo_core::{HandoffKind, MilestoneStatus};
    use swarmoo_daemon::orchestrator::handoff_ops::build_and_validate_handoff;
    use swarmoo_daemon::orchestrator::teamwork::reconcile_on_boot;
    use swarmoo_worktree::CheckpointTrailer;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let pid = setup_git_project(&h, "proj-rec", repo.path()).await;

    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "boot reconcile forward".into(),
            constraints: vec!["keep clean".into()],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![MilestoneSpec {
                id: "ms-1".into(),
                seq_order: 1,
                title: "m1".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: MilestoneExecutionMode::SingleWorker,
                scope: None,
                write_allowlist: vec!["src/**".into()],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: None,
                criteria: vec![],
                ratchet_ids: vec![],
                inline_ratchets: vec![],
                swarm_tasks: vec![],
            }],
            swarm_tasks: vec![],
            config: OrchestrationConfig::default(),
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let run_id = tw.summary.id.clone();
    let mut rec = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    let project = h.core().store().get_project(&pid).unwrap().unwrap();
    let int_wt = h.core().paths().worktree_dir(&pid, &format!("orch-{run_id}"));

    // 1. Rotating WITH committed valid handoff for gen=2 rolls forward cleanly.
    let ho = build_and_validate_handoff(
        h.core(),
        &rec,
        &project,
        &int_wt,
        rec.base_commit_sha.as_deref(),
        None,
        1,
        2,
        HandoffKind::GenerationRotation,
        false,
    )
    .await
    .unwrap();
    h.core().store().insert_generation_handoff(ho).await.unwrap();
    rec.status = OrchestrationRunStatus::Rotating;
    h.core().store().upsert_orchestration_run(rec.clone()).await.unwrap();

    let wt_mgr = swarmoo_worktree::WorktreeManager::new(h.core().paths().clone());
    let t1 = Utc.with_ymd_and_hms(2026, 8, 1, 0, 0, 0).unwrap().timestamp();
    reconcile_on_boot(h.core().store(), &wt_mgr, h.core().paths(), t1)
        .await
        .unwrap();
    let after_fwd = h.core().store().get_orchestration_run(&run_id).unwrap().unwrap();
    assert_eq!(after_fwd.current_generation, 2);
    assert_eq!(after_fwd.status, OrchestrationRunStatus::Running);
    assert!(
        tw.external_artifacts_dir
            .unwrap()
            .join("generations/gen-0002/handoff.md")
            .exists()
    );

    // 2. Auditing with existing Swarmoo-Checkpoint trailer on integration branch reconciles Completed forward!
    let cp_sha = wt_mgr
        .commit_checkpoint(
            &int_wt,
            repo.path(),
            &CheckpointTrailer {
                run_id: run_id.clone(),
                milestone_id: "ms-1".into(),
                attempt: 1,
                diff_digest: "a".repeat(64),
            },
            "checkpoint ms-1",
        )
        .unwrap();
    let mut ms = h
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-1")
        .unwrap()
        .unwrap();
    ms.status = MilestoneStatus::Auditing;
    h.core().store().upsert_orchestration_milestone(ms).await.unwrap();
    let mut rec2 = after_fwd;
    rec2.status = OrchestrationRunStatus::Auditing;
    h.core().store().upsert_orchestration_run(rec2).await.unwrap();

    reconcile_on_boot(h.core().store(), &wt_mgr, h.core().paths(), t1 + 10)
        .await
        .unwrap();
    let ms_after = h
        .core()
        .store()
        .get_orchestration_milestone(&run_id, "ms-1")
        .unwrap()
        .unwrap();
    assert_eq!(ms_after.status, MilestoneStatus::Completed);
    assert_eq!(ms_after.checkpoint_commit_sha.as_deref(), Some(cp_sha.as_str()));

    h.shutdown().await;
}

#[tokio::test]
async fn plan_approval_resubmit_merge_conflict_l1_only_non_git_goal_criteria_and_nested_swarm() {
    use swarmoo_core::{
        AuditLayer, CompletionCriterion, MilestoneExecutionMode, MilestoneStatus, PlanProposal,
        RatchetSpec, RiskLane, SwarmTaskSpec,
    };
    use swarmoo_daemon::orchestrator::audit::{
        default_required_audit_layers_for_run, evaluate_milestone_completion,
    };
    use swarmoo_daemon::orchestrator::teamwork::begin_milestone_audit;

    let home = tempdir().unwrap();
    let repo = tempdir().unwrap();
    let _base = init_git_repo(repo.path());
    let non_git = tempdir().unwrap();
    std::fs::write(non_git.path().join("ok.txt"), "ready\n").unwrap();

    let h = DaemonHarness::start(home.path().to_path_buf()).await;
    let pid = setup_git_project(&h, "proj-tw-reg", repo.path()).await;
    let ng_pid = match h
        .request(IpcRequest::ProjectUpsert(ProjectSpec {
            id: Some("proj-nongit".into()),
            name: "nongit".into(),
            primary_repo_path: non_git.path().to_path_buf(),
            readonly_repos: vec![],
            safety_mode: SafetyMode::Tiered,
            jrpg_theme: JrpgTheme::Office,
            template_source: None,
            config_json: None,
            spawn_admin: false,
        }))
        .await
    {
        IpcResponse::Project(p) => p.id,
        other => panic!("expected Project, got {other:?}"),
    };

    // 1. Plain Teamwork with RatchetPass still defaults to L1+L2+L3; Goal alias defaults to L1+L2.
    let crit = vec![CompletionCriterion::RatchetPass {
        ratchet_id: "r1".into(),
    }];
    assert_eq!(
        default_required_audit_layers_for_run(None, &crit),
        vec![
            AuditLayer::DeterministicRatchet,
            AuditLayer::SpecConformance,
            AuditLayer::AdversarialAudit,
        ]
    );
    assert_eq!(
        default_required_audit_layers_for_run(Some("goal"), &crit),
        vec![AuditLayer::DeterministicRatchet, AuditLayer::SpecConformance]
    );

    // 2. Planner resubmission CANNOT bypass require_plan_approval (neither while awaiting nor after reject).
    let tw = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "approval gate regression".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                require_plan_approval: true,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let tw_id = tw.summary.id.clone();
    let sample_proposal = PlanProposal {
        milestones: vec![MilestoneSpec {
            id: "ms-a".into(),
            seq_order: 1,
            title: "first".into(),
            description: String::new(),
            deps: vec![],
            execution_mode: MilestoneExecutionMode::Swarm,
            scope: None,
            write_allowlist: vec!["src/**".into()],
            protected_paths: vec![],
            allow_test_modification: false,
            required_audit_layers: Some(vec![AuditLayer::DeterministicRatchet]),
            criteria: vec![],
            ratchet_ids: vec![],
            inline_ratchets: vec![],
            swarm_tasks: vec![SwarmTaskSpec {
                local_task_id: "sub1".into(),
                title: "nested swarm subtask".into(),
                description: String::new(),
                deps: vec![],
                scope: None,
                write_allowlist: vec!["src/a.rs".into()],
                lane: RiskLane::Fast,
                criteria: vec![],
                ratchets: vec![],
            }],
        }],
        proposed_ratchets: vec![],
        summary: Some("v1".into()),
    };

    let first = h
        .request(IpcRequest::OrchestrationProposePlan {
            run_id: tw_id.clone(),
            proposal: sample_proposal.clone(),
        })
        .await;
    assert!(matches!(
        first,
        IpcResponse::OrchestrationRun(ref d) if d.summary.status == OrchestrationRunStatus::AwaitingPlanApproval
    ));
    // Nested Swarm subtask must be persisted in SQLite!
    let persisted_subs = h
        .core()
        .store()
        .list_tasks_by_orchestration(&tw_id, Some("ms-a"))
        .unwrap();
    assert_eq!(persisted_subs.len(), 1);
    assert_eq!(persisted_subs[0].local_task_id.as_deref(), Some("sub1"));

    // Duplicate resubmit while awaiting approval MUST be rejected!
    let dup = h
        .request(IpcRequest::OrchestrationProposePlan {
            run_id: tw_id.clone(),
            proposal: sample_proposal.clone(),
        })
        .await;
    assert!(
        matches!(dup, IpcResponse::Error { ref code, .. } if code == "invalid_state_transition"),
        "duplicate propose while awaiting approval must fail, got {dup:?}"
    );

    // Reject plan -> Planning, then resubmit MUST re-enter AwaitingPlanApproval (NEVER Running)!
    let rejected = h
        .request(IpcRequest::OrchestrationApprovePlan {
            run_id: tw_id.clone(),
            approved: false,
            note: Some("revise".into()),
        })
        .await;
    assert!(matches!(
        rejected,
        IpcResponse::OrchestrationRun(ref d) if d.summary.status == OrchestrationRunStatus::Planning
    ));
    let resub = h
        .request(IpcRequest::OrchestrationProposePlan {
            run_id: tw_id.clone(),
            proposal: sample_proposal,
        })
        .await;
    assert!(
        matches!(resub, IpcResponse::OrchestrationRun(ref d) if d.summary.status == OrchestrationRunStatus::AwaitingPlanApproval),
        "resubmission after reject must re-enter AwaitingPlanApproval, got {resub:?}"
    );

    // 3. Goal with auto_decompose=true retains & enforces original spec.criteria AND binds
    // caller-supplied trusted inline_ratchets on Planner proposal!
    let goal_auto = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid.clone(),
            strategy: OrchestrationStrategyInput::Goal,
            objective: "auto decompose goal".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![
                CompletionCriterion::FileExists {
                    path: "must_exist.txt".into(),
                },
                CompletionCriterion::RatchetPass {
                    ratchet_id: "cli-ratchet-1".into(),
                },
            ],
            inline_ratchets: vec![RatchetSpec {
                id: "cli-ratchet-1".into(),
                command: "true".into(),
                args: vec![],
                timeout_secs: 10,
                working_subdir: None,
            }],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                auto_decompose: true,
                require_plan_approval: false,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let ga_id = goal_auto.summary.id.clone();
    let ga_planned = match h
        .request(IpcRequest::OrchestrationProposePlan {
            run_id: ga_id.clone(),
            proposal: PlanProposal {
                milestones: vec![MilestoneSpec {
                    id: "ms-1".into(),
                    seq_order: 1,
                    title: "step 1".into(),
                    description: String::new(),
                    deps: vec![],
                    execution_mode: MilestoneExecutionMode::SingleWorker,
                    scope: None,
                    write_allowlist: vec!["src/**".into()],
                    protected_paths: vec![],
                    allow_test_modification: false,
                    required_audit_layers: None,
                    criteria: vec![], // Planner omitted original Goal criteria!
                    ratchet_ids: vec![],
                    inline_ratchets: vec![],
                    swarm_tasks: vec![],
                }],
                proposed_ratchets: vec![],
                summary: None,
            },
        })
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    assert!(
        ga_planned.milestones[0]
            .criteria
            .contains(&CompletionCriterion::FileExists {
                path: "must_exist.txt".into(),
            }),
        "auto_decompose Goal must retain and enforce original criteria: {:?}",
        ga_planned.milestones[0].criteria
    );
    assert!(
        ga_planned.milestones[0]
            .criteria
            .contains(&CompletionCriterion::RatchetPass {
                ratchet_id: "cli-ratchet-1".into(),
            }),
        "auto_decompose Goal must retain caller RatchetPass criterion: {:?}",
        ga_planned.milestones[0].criteria
    );
    assert!(
        ga_planned.milestones[0]
            .ratchet_ids
            .iter()
            .any(|id| id == "cli-ratchet-1"),
        "auto_decompose Goal must bind trusted inline ratchet id onto milestone: {:?}",
        ga_planned.milestones[0].ratchet_ids
    );
    let bound_inline = ga_planned
        .paused_cursor_json
        .as_ref()
        .and_then(|c| c.get("inline_ratchets_by_ms"))
        .and_then(|m| m.get("ms-1"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().any(|r| r.get("id").and_then(|s| s.as_str()) == Some("cli-ratchet-1")))
        .unwrap_or(false);
    assert!(
        bound_inline,
        "auto_decompose Goal must persist trusted inline ratchet in inline_ratchets_by_ms: {:?}",
        ga_planned.paused_cursor_json
    );

    // 4. Non-Git L1-only milestone completes cleanly without `git status` error or Auditing stall!
    let ng_run = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: ng_pid,
            strategy: OrchestrationStrategyInput::Goal,
            objective: "non-git l1 only".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![CompletionCriterion::FileExists {
                path: "ok.txt".into(),
            }],
            inline_ratchets: vec![RatchetSpec {
                id: "ok".into(),
                command: "true".into(),
                args: vec![],
                timeout_secs: 10,
                working_subdir: None,
            }],
            milestones: vec![],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                required_audit_layers: Some(vec![AuditLayer::DeterministicRatchet]),
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let ng_id = ng_run.summary.id.clone();
    let snap = swarmoo_daemon::ratchet::FileSnapshot::capture(non_git.path()).unwrap();
    h.core()
        .store()
        .upsert_orchestration_milestone({
            let mut m = h
                .core()
                .store()
                .get_orchestration_milestone(&ng_id, "ms-goal-1")
                .unwrap()
                .unwrap();
            m.worktree_path = Some(non_git.path().to_path_buf());
            m
        })
        .await
        .unwrap();
    let _ = snap;
    begin_milestone_audit(h.core(), &ng_id, "ms-goal-1", None).await;
    let ng_after = h
        .core()
        .store()
        .get_orchestration_run(&ng_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        ng_after.status,
        OrchestrationRunStatus::Completed,
        "non-Git L1-only milestone must pass L1 and complete immediately"
    );

    // 5. Git merge conflict in evaluate_milestone_completion MUST preserve child worktree and NOT mark Completed!
    let mc_run = match h
        .request(IpcRequest::OrchestrationStart(OrchestrationStartSpec {
            project_id: pid,
            strategy: OrchestrationStrategyInput::Teamwork,
            objective: "merge conflict integrity".into(),
            constraints: vec![],
            spec_key: None,
            criteria: vec![],
            inline_ratchets: vec![],
            milestones: vec![MilestoneSpec {
                id: "ms-conf".into(),
                seq_order: 1,
                title: "conflict".into(),
                description: String::new(),
                deps: vec![],
                execution_mode: MilestoneExecutionMode::SingleWorker,
                scope: None,
                write_allowlist: vec!["README.md".into()],
                protected_paths: vec![],
                allow_test_modification: false,
                required_audit_layers: Some(vec![AuditLayer::DeterministicRatchet]),
                criteria: vec![],
                ratchet_ids: vec![],
                inline_ratchets: vec![],
                swarm_tasks: vec![],
            }],
            swarm_tasks: vec![],
            config: OrchestrationConfig {
                max_audit_attempts: 2,
                ..Default::default()
            },
        }))
        .await
    {
        IpcResponse::OrchestrationRun(d) => d,
        other => panic!("expected OrchestrationRun, got {other:?}"),
    };
    let mc_id = mc_run.summary.id.clone();
    let base_sha = mc_run.base_commit_sha.clone().unwrap();
    let wt_mgr = swarmoo_worktree::WorktreeManager::new(h.core().paths().clone());
    let int_h = wt_mgr
        .ensure_orchestration_worktree("proj-tw-reg", &mc_id, repo.path(), &base_sha)
        .unwrap();
    let ms_h = wt_mgr
        .ensure_milestone_worktree(&int_h, &mc_id, "ms-conf")
        .unwrap();
    // Create conflicting edits on README.md on BOTH integration branch and milestone branch!
    std::fs::write(int_h.path.join("README.md"), "integration side\n").unwrap();
    git(&int_h.path, &["add", "README.md"]);
    git(&int_h.path, &["commit", "-m", "int side"]);
    std::fs::write(ms_h.path.join("README.md"), "milestone side\n").unwrap();
    git(&ms_h.path, &["add", "README.md"]);
    git(&ms_h.path, &["commit", "-m", "ms side"]);

    let mut ms_rec = h
        .core()
        .store()
        .get_orchestration_milestone(&mc_id, "ms-conf")
        .unwrap()
        .unwrap();
    ms_rec.worktree_path = Some(ms_h.path.clone());
    ms_rec.audit_base_commit_sha = Some(base_sha);
    ms_rec.audit_attempts = 1;
    ms_rec.status = MilestoneStatus::Auditing;
    h.core()
        .store()
        .upsert_orchestration_milestone(ms_rec)
        .await
        .unwrap();

    // Seed passing L1 verdict for the conflicting milestone tree.
    let live_digest =
        swarmoo_worktree::compute_diff_digest(&ms_h.path, &mc_run.base_commit_sha.unwrap()).unwrap();
    h.core()
        .store()
        .upsert_audit_verdict(swarmoo_core::AuditVerdict {
            id: format!("av-{mc_id}-ms-conf-a1-l1"),
            run_id: mc_id.clone(),
            milestone_scope: "ms-conf".into(),
            audit_attempt: 1,
            layer: AuditLayer::DeterministicRatchet,
            snapshot: swarmoo_core::AuditSnapshotRef {
                audited_diff_digest: live_digest,
                audited_base_commit_sha: None,
                audit_config_version: 1,
            },
            superseded: false,
            auditor_run_id: None,
            auditor_engine: None,
            approved: true,
            winner_candidate: None,
            summary: "ok".into(),
            findings: vec![],
            evidence_json: serde_json::json!({}),
            created_at: h.core().now_utc_ts(),
        })
        .await
        .unwrap();

    let res_status = evaluate_milestone_completion(h.core(), &mc_id, "ms-conf", 1)
        .await
        .unwrap();
    assert_eq!(
        res_status,
        MilestoneStatus::BlockedByAudit,
        "merge conflict must NOT mark milestone Completed"
    );
    assert!(
        ms_h.path.exists(),
        "child milestone worktree must be preserved on merge conflict"
    );

    h.shutdown().await;
}
