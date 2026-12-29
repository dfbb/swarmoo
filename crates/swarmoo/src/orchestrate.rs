use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{ArgAction, Args, Subcommand};
use serde::de::DeserializeOwned;
use swarmoo_core::orchestration::MilestoneSpec;
use swarmoo_core::{
    AuditLayer, BudgetTopUp, CompletionCriterion, DEFAULT_LIST_LIMIT, FindingAdjudication,
    IpcRequest, MergePolicy, OrchestrationConfig, OrchestrationRunStatus,
    OrchestrationStartSpec, OrchestrationStrategyInput, PlanProposal, RatchetSpec, RequestContext,
    ReviewFinding, SwarmBusKind, SwarmTaskSpec, SwarmooPaths, default_ratchet_timeout_secs,
};

use crate::{normalize_all_filter, parse_enum, send_payload};

#[derive(Subcommand)]
pub(crate) enum OrchestrateAction {
    /// Start a boost, swarm, teamwork, or goal orchestration run
    Start(StartArgs),
    /// List orchestration runs
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Show detailed status, milestones, audits, and handoff for a run
    Show { run_id: String },
    /// Pause an active orchestration run
    Pause {
        run_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Resume a paused, escalated, or stopped orchestration run
    Resume {
        run_id: String,
        #[arg(long)]
        steering: Option<String>,
        #[arg(long = "add-constraint")]
        add_constraints: Vec<String>,
        #[arg(long)]
        extra_rounds: Option<u32>,
        #[arg(long)]
        extra_generations: Option<u32>,
        #[arg(long)]
        extra_audit_attempts: Option<u32>,
        #[arg(long)]
        extra_wall_clock_secs: Option<u64>,
        #[arg(long)]
        extra_tokens: Option<u64>,
        #[arg(long)]
        retry_milestone: Option<String>,
    },
    /// Cancel an orchestration run
    Cancel { run_id: String },
    /// Trigger an explicit generation rotation and Dual-Layer handoff
    Rotate {
        run_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Inspect a verified Generation Handoff or Failover snapshot
    Handoff {
        run_id: String,
        #[arg(long)]
        generation: Option<u32>,
        #[arg(long)]
        handoff_id: Option<String>,
    },
    /// Propose an initial or incomplete-only Milestone plan (Planner / Human)
    ProposePlan {
        run_id: String,
        #[arg(long)]
        json: String,
    },
    /// Approve or reject a proposed Milestone plan (Human only)
    ApprovePlan {
        run_id: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// Approve or reject a Planner-proposed Ratchet (Human only)
    ApproveRatchet {
        run_id: String,
        proposed_ratchet_id: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// Submit a structured L2/L3/Challenge audit verdict (assigned read-only Worker)
    Audit {
        run_id: String,
        milestone_scope: String,
        #[arg(long)]
        layer: String,
        #[arg(long, action = ArgAction::Set)]
        approved: bool,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        findings_json: Option<String>,
        #[arg(long)]
        winner: Option<String>,
    },
    /// Accept or drop an audit finding (Human only)
    Adjudicate {
        run_id: String,
        milestone_scope: String,
        attempt: u32,
        layer: String,
        index: usize,
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        drop: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// Read, post, or acknowledge typed Swarm Bus messages
    Bus {
        #[command(subcommand)]
        action: BusAction,
    },
}

#[derive(Subcommand)]
pub(crate) enum BusAction {
    Post {
        run_id: String,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long, default_value = "progress")]
        kind: String,
        #[arg(long)]
        content: String,
        #[arg(long = "mention")]
        mentions: Vec<String>,
        #[arg(long)]
        reply_to: Option<u64>,
        #[arg(long, action = ArgAction::Set)]
        requires_ack: Option<bool>,
    },
    Read {
        run_id: String,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        since_seq: Option<u64>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        mention: Option<String>,
    },
    Ack {
        run_id: String,
        seq: u64,
    },
}

#[derive(Args)]
pub(crate) struct StartArgs {
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    strategy: String,
    #[arg(long)]
    objective: String,
    #[command(flatten)]
    common: StartCommonArgs,
    #[arg(long)]
    explore_candidates: Option<u32>,
    #[arg(long)]
    plateau_limit: Option<u32>,
    #[arg(long)]
    max_parallel: Option<usize>,
    #[arg(long)]
    milestones_json: Option<String>,
    #[arg(long)]
    swarm_tasks_json: Option<String>,
}

#[derive(Args)]
pub(crate) struct GoalArgs {
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    objective: String,
    #[command(flatten)]
    common: StartCommonArgs,
}

#[derive(Args)]
pub(crate) struct StartCommonArgs {
    #[arg(long = "constraint")]
    constraints: Vec<String>,
    #[arg(long = "criterion")]
    criteria: Vec<String>,
    #[arg(long = "ratchet-cmd")]
    ratchet_cmds: Vec<String>,
    #[arg(long)]
    spec_file: Option<PathBuf>,
    #[arg(long)]
    max_rounds: Option<u32>,
    #[arg(long)]
    max_generations: Option<u32>,
    #[arg(long)]
    auto_decompose: bool,
    #[arg(long)]
    require_plan_approval: bool,
    #[arg(long)]
    allow_test_modification: bool,
    #[arg(long = "protected-path")]
    protected_paths: Vec<String>,
    #[arg(long)]
    merge_policy: Option<String>,
}

pub(crate) async fn dispatch_orchestrate(
    paths: &SwarmooPaths,
    action: OrchestrateAction,
) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        OrchestrateAction::Start(args) => {
            let project_id = ctx.resolve_project(args.project).map_err(anyhow::Error::msg)?;
            let strategy = parse_enum::<OrchestrationStrategyInput>(&args.strategy, "strategy")?;
            let mut config = build_common_config(&args.common)?;
            if let Some(n) = args.explore_candidates {
                config.explore_candidates = n;
            }
            if let Some(n) = args.plateau_limit {
                config.plateau_limit = n;
            }
            if let Some(n) = args.max_parallel {
                config.max_parallel_workers = n;
            }
            let (criteria, inline_ratchets) = parse_criteria_and_ratchets(&args.common)?;
            let milestones: Vec<MilestoneSpec> = args
                .milestones_json
                .as_deref()
                .map(|raw| load_json_or_file(raw, "--milestones-json"))
                .transpose()?
                .unwrap_or_default();
            let swarm_tasks: Vec<SwarmTaskSpec> = args
                .swarm_tasks_json
                .as_deref()
                .map(|raw| load_json_or_file(raw, "--swarm-tasks-json"))
                .transpose()?
                .unwrap_or_default();
            let spec = OrchestrationStartSpec {
                project_id,
                strategy,
                objective: args.objective,
                constraints: args.common.constraints,
                spec_key: args
                    .common
                    .spec_file
                    .map(|p| p.to_string_lossy().into_owned()),
                criteria,
                inline_ratchets,
                milestones,
                swarm_tasks,
                config,
            };
            send_payload(paths, &IpcRequest::OrchestrationStart(spec)).await
        }
        OrchestrateAction::List {
            project,
            strategy,
            status,
            limit,
        } => {
            let strategy_enum = strategy
                .map(|raw| parse_enum::<OrchestrationStrategyInput>(&raw, "strategy"))
                .transpose()?;
            let status_enum = status
                .map(|raw| parse_enum::<OrchestrationRunStatus>(&raw, "status"))
                .transpose()?;
            send_payload(
                paths,
                &IpcRequest::OrchestrationList {
                    project_id: normalize_all_filter(project.or(ctx.project_id)),
                    strategy: strategy_enum,
                    status: status_enum,
                    limit: Some(limit.unwrap_or(DEFAULT_LIST_LIMIT)),
                },
            )
            .await
        }
        OrchestrateAction::Show { run_id } => {
            send_payload(paths, &IpcRequest::OrchestrationGet { run_id }).await
        }
        OrchestrateAction::Pause { run_id, reason } => {
            send_payload(paths, &IpcRequest::OrchestrationPause { run_id, reason }).await
        }
        OrchestrateAction::Resume {
            run_id,
            steering,
            add_constraints,
            extra_rounds,
            extra_generations,
            extra_audit_attempts,
            extra_wall_clock_secs,
            extra_tokens,
            retry_milestone,
        } => {
            let has_top_up = extra_rounds.is_some()
                || extra_generations.is_some()
                || extra_audit_attempts.is_some()
                || extra_wall_clock_secs.is_some()
                || extra_tokens.is_some();
            let budget_top_up = has_top_up.then_some(BudgetTopUp {
                extra_rounds,
                extra_generations,
                extra_audit_attempts,
                extra_wall_clock_secs,
                extra_tokens,
            });
            send_payload(
                paths,
                &IpcRequest::OrchestrationResume {
                    run_id,
                    steering_note: steering,
                    add_constraints,
                    budget_top_up,
                    retry_milestone_id: retry_milestone,
                },
            )
            .await
        }
        OrchestrateAction::Cancel { run_id } => {
            send_payload(paths, &IpcRequest::OrchestrationCancel { run_id }).await
        }
        OrchestrateAction::Rotate { run_id, reason } => {
            send_payload(paths, &IpcRequest::OrchestrationRotate { run_id, reason }).await
        }
        OrchestrateAction::Handoff {
            run_id,
            generation,
            handoff_id,
        } => {
            send_payload(
                paths,
                &IpcRequest::OrchestrationHandoffGet {
                    run_id,
                    generation,
                    handoff_id,
                },
            )
            .await
        }
        OrchestrateAction::ProposePlan { run_id, json } => {
            let proposal: PlanProposal = load_json_or_file(&json, "--json")?;
            send_payload(
                paths,
                &IpcRequest::OrchestrationProposePlan { run_id, proposal },
            )
            .await
        }
        OrchestrateAction::ApprovePlan {
            run_id,
            approve,
            reject,
            note,
        } => {
            let approved = parse_approve_reject(approve, reject)?;
            send_payload(
                paths,
                &IpcRequest::OrchestrationApprovePlan {
                    run_id,
                    approved,
                    note,
                },
            )
            .await
        }
        OrchestrateAction::ApproveRatchet {
            run_id,
            proposed_ratchet_id,
            approve,
            reject,
            note,
        } => {
            let approved = parse_approve_reject(approve, reject)?;
            send_payload(
                paths,
                &IpcRequest::OrchestrationApproveRatchet {
                    run_id,
                    proposed_ratchet_id,
                    approved,
                    note,
                },
            )
            .await
        }
        OrchestrateAction::Audit {
            run_id,
            milestone_scope,
            layer,
            approved,
            summary,
            findings_json,
            winner,
        } => {
            let layer_enum = parse_enum::<AuditLayer>(&layer, "layer")?;
            let findings: Vec<ReviewFinding> = findings_json
                .as_deref()
                .map(|raw| load_json_or_file(raw, "--findings-json"))
                .transpose()?
                .unwrap_or_default();
            send_payload(
                paths,
                &IpcRequest::OrchestrationAuditSubmit {
                    run_id,
                    milestone_scope,
                    layer: layer_enum,
                    approved,
                    summary,
                    findings,
                    winner_candidate: winner,
                },
            )
            .await
        }
        OrchestrateAction::Adjudicate {
            run_id,
            milestone_scope,
            attempt,
            layer,
            index,
            accept,
            drop,
            note,
        } => {
            let adjudication = match (accept, drop) {
                (true, false) => FindingAdjudication::Accept,
                (false, true) => FindingAdjudication::Drop,
                _ => bail!("specify exactly one of --accept or --drop"),
            };
            let layer_enum = parse_enum::<AuditLayer>(&layer, "layer")?;
            send_payload(
                paths,
                &IpcRequest::OrchestrationAdjudicateFinding {
                    run_id,
                    milestone_scope,
                    audit_attempt: attempt,
                    layer: layer_enum,
                    finding_index: index,
                    adjudication,
                    note,
                },
            )
            .await
        }
        OrchestrateAction::Bus { action } => match action {
            BusAction::Post {
                run_id,
                channel,
                kind,
                content,
                mentions,
                reply_to,
                requires_ack,
            } => {
                let kind_enum = parse_enum::<SwarmBusKind>(&kind, "kind")?;
                send_payload(
                    paths,
                    &IpcRequest::SwarmBusPost {
                        run_id,
                        channel,
                        kind: kind_enum,
                        content,
                        mentions,
                        reply_to_seq: reply_to,
                        requires_ack,
                    },
                )
                .await
            }
            BusAction::Read {
                run_id,
                channel,
                since_seq,
                limit,
                mention,
            } => {
                send_payload(
                    paths,
                    &IpcRequest::SwarmBusRead {
                        run_id,
                        channel,
                        since_seq,
                        limit,
                        mention_target: mention,
                    },
                )
                .await
            }
            BusAction::Ack { run_id, seq } => {
                send_payload(paths, &IpcRequest::SwarmBusAck { run_id, seq }).await
            }
        },
    }
}

pub(crate) async fn dispatch_goal(paths: &SwarmooPaths, args: GoalArgs) -> Result<i32> {
    let (criteria, inline_ratchets) = parse_criteria_and_ratchets(&args.common)?;
    if criteria.is_empty() {
        bail!("goal_requires_completion_criterion: pass at least one --criterion or --ratchet-cmd");
    }
    let ctx = RequestContext::from_env(true);
    let project_id = ctx.resolve_project(args.project).map_err(anyhow::Error::msg)?;
    let config = build_common_config(&args.common)?;
    let spec = OrchestrationStartSpec {
        project_id,
        strategy: OrchestrationStrategyInput::Goal,
        objective: args.objective,
        constraints: args.common.constraints,
        spec_key: args
            .common
            .spec_file
            .map(|p| p.to_string_lossy().into_owned()),
        criteria,
        inline_ratchets,
        milestones: Vec::new(),
        swarm_tasks: Vec::new(),
        config,
    };
    send_payload(paths, &IpcRequest::OrchestrationStart(spec)).await
}

fn build_common_config(common: &StartCommonArgs) -> Result<OrchestrationConfig> {
    let mut config = OrchestrationConfig::default();
    if let Some(n) = common.max_rounds {
        config.max_rounds = n;
    }
    if let Some(n) = common.max_generations {
        config.max_generations = n;
    }
    config.auto_decompose = common.auto_decompose;
    config.require_plan_approval = common.require_plan_approval;
    config.allow_test_modification = common.allow_test_modification;
    config.protected_paths = common.protected_paths.clone();
    if let Some(raw) = common.merge_policy.as_deref() {
        config.merge_policy = parse_enum::<MergePolicy>(raw, "merge_policy")?;
    }
    Ok(config)
}

fn parse_criteria_and_ratchets(
    common: &StartCommonArgs,
) -> Result<(Vec<CompletionCriterion>, Vec<RatchetSpec>)> {
    let mut criteria = Vec::with_capacity(common.criteria.len() + common.ratchet_cmds.len());
    for raw in &common.criteria {
        criteria.push(parse_criterion(raw)?);
    }
    let mut inline_ratchets = Vec::with_capacity(common.ratchet_cmds.len());
    for (idx, cmd) in common.ratchet_cmds.iter().enumerate() {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            bail!("--ratchet-cmd cannot be empty");
        }
        let id = format!("cli-ratchet-{}", idx + 1);
        inline_ratchets.push(RatchetSpec {
            id: id.clone(),
            command: "sh".into(),
            args: vec!["-c".into(), trimmed.to_string()],
            timeout_secs: default_ratchet_timeout_secs(),
            working_subdir: None,
        });
        criteria.push(CompletionCriterion::RatchetPass { ratchet_id: id });
    }
    Ok((criteria, inline_ratchets))
}

fn parse_criterion(raw: &str) -> Result<CompletionCriterion> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--criterion cannot be empty");
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str::<CompletionCriterion>(trimmed)
            .with_context(|| format!("invalid JSON --criterion: `{trimmed}`"));
    }
    if trimmed == "clean_git_status" {
        return Ok(CompletionCriterion::CleanGitStatus);
    }
    if let Some(id) = trimmed.strip_prefix("ratchet:") {
        let id = id.trim();
        if id.is_empty() {
            bail!("invalid --criterion `{trimmed}`: empty ratchet id");
        }
        return Ok(CompletionCriterion::RatchetPass {
            ratchet_id: id.to_string(),
        });
    }
    if let Some(path) = trimmed
        .strip_prefix("file:")
        .or_else(|| trimmed.strip_prefix("file_exists:"))
    {
        let path = path.trim();
        if path.is_empty() {
            bail!("invalid --criterion `{trimmed}`: empty path");
        }
        return Ok(CompletionCriterion::FileExists {
            path: path.to_string(),
        });
    }
    if let Some(n_raw) = trimmed.strip_prefix("max_diff_lines:") {
        let max_lines: u32 = n_raw
            .trim()
            .parse()
            .with_context(|| format!("invalid --criterion `{trimmed}`: expected integer"))?;
        return Ok(CompletionCriterion::MaxDiffLines { max_lines });
    }
    if let Some(rest) = trimmed.strip_prefix("bb:") {
        let (key, min_version) = match rest.split_once("@v") {
            Some((k, v)) => {
                let ver: u64 = v.trim().parse().with_context(|| {
                    format!("invalid --criterion `{trimmed}`: expected integer version")
                })?;
                (k.trim(), Some(ver))
            }
            None => (rest.trim(), None),
        };
        if key.is_empty() {
            bail!("invalid --criterion `{trimmed}`: empty blackboard key");
        }
        return Ok(CompletionCriterion::BlackboardKeyPresent {
            key: key.to_string(),
            min_version,
        });
    }
    bail!(
        "invalid --criterion `{trimmed}` (expected JSON object or ratchet:<id>, file:<path>, clean_git_status, max_diff_lines:<N>, bb:<key>[@v<N>])"
    )
}

fn parse_approve_reject(approve: bool, reject: bool) -> Result<bool> {
    match (approve, reject) {
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        _ => bail!("specify exactly one of --approve or --reject"),
    }
}

fn load_json_or_file<T: DeserializeOwned>(raw: &str, label: &str) -> Result<T> {
    let trimmed = raw.trim();
    let payload = if let Some(path_str) = trimmed.strip_prefix('@') {
        fs::read_to_string(path_str)
            .with_context(|| format!("failed to read {label} file `{path_str}`"))?
    } else if !trimmed.starts_with('{') && !trimmed.starts_with('[') && Path::new(trimmed).is_file() {
        fs::read_to_string(trimmed)
            .with_context(|| format!("failed to read {label} file `{trimmed}`"))?
    } else {
        trimmed.to_string()
    };
    serde_json::from_str::<T>(&payload).with_context(|| format!("invalid JSON for {label}"))
}
