mod orchestrate;
mod shim;

use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use swarmoo_core::{
    AssetLayer, BindOp, BindingScope, BotRole, BotSpawnSpec, BotState, CapabilityBinding,
    CapabilityKind, DEFAULT_LIST_LIMIT, EngineKind, FindingAdjudication, InboxCategory, InboxNew,
    InboxScope, InboxStatus, IpcClient, IpcRequest, IpcResponse, ModelSlot, PowCommandResult,
    PowEvidence, RatchetSpec, RequestContext, ReviewFinding, ReviewSeverity, RiskLane, SafetyMode,
    SkillActivationMode, SkillBindingEntry, SwarmooPaths, TaskExecutionMode, TaskSpec, TaskStatus,
    VersionPin, WorkerRunStatus, ops::validate_review_findings,
};

#[derive(Parser)]
#[command(name = "swarmoo", version, about = "Single-binary local multi-CLI orchestrator")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch lightweight ratatui TUI client attached to the daemon
    Tui,
    /// Manage or run the resident headless daemon
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Run 25-tool stdio MCP server
    Mcp,
    /// Interact with User/Bot Inbox
    Inbox {
        #[command(subcommand)]
        action: InboxAction,
    },
    /// Read/write/search versioned CAS Blackboard
    Bb {
        #[command(subcommand)]
        action: BbAction,
    },
    /// Post/list Project Chat messages
    Chat {
        #[command(subcommand)]
        action: ChatAction,
    },
    /// Shorthand for posting a message to Project Chat or directing @bot
    Msg {
        /// Message words (first arg may be @bot for directed mention)
        words: Vec<String>,
    },
    /// List or spawn resident PTY bots in a project
    Bot {
        #[command(subcommand)]
        action: BotAction,
    },
    /// List Swarmoo projects for cross-project discovery
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Manage Skills (list, read, save, import, trust, versions, rollback)
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Manage Prompts (list, get, save, delete-override, versions, rollback)
    Prompt {
        #[command(subcommand)]
        action: AssetAction,
    },
    /// Manage Scenarios (list, get, save, delete-override, versions, rollback)
    Scenario {
        #[command(subcommand)]
        action: AssetAction,
    },
    /// Manage 4-layer capability bindings and Effective Context Preview
    Capability {
        #[command(subcommand)]
        action: CapabilityAction,
    },
    /// Create, list, submit Proof-of-Work, review, adjudicate, or run ratchets for tasks
    Task {
        #[command(subcommand)]
        action: TaskAction,
    },
    /// Start, inspect, control, audit, and coordinate multi-agent orchestration runs
    Orchestrate {
        #[command(subcommand)]
        action: orchestrate::OrchestrateAction,
    },
    /// Direct entry alias for goal-mode Teamwork orchestration (requires >= 1 criterion)
    Goal(orchestrate::GoalArgs),
    /// Inspect or cancel headless Worker runs
    Worker {
        #[command(subcommand)]
        action: WorkerAction,
    },
    /// Fetch workspace snapshot or report a lightweight CLI state hook
    Status {
        #[arg(long)]
        report: Option<String>,
        #[arg(long)]
        bot: Option<String>,
    },
    /// Internal runtime PATH/git shim gate callback
    #[command(name = "__shim", hide = true, trailing_var_arg = true)]
    Shim {
        tool: String,
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    Run {
        #[arg(long, env = "SWARMOO_DEBUG_API_PORT")]
        debug_api_port: Option<u16>,
        #[arg(long)]
        debug_api_cors: bool,
        #[arg(long, env = "SWARMOO_DEBUG_API_TOKEN")]
        debug_api_token: Option<String>,
    },
    Stop,
    Status,
    InstallService,
    UninstallService,
}

#[derive(Subcommand)]
enum ProjectAction {
    List,
}

#[derive(Subcommand)]
enum SkillAction {
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        bot: Option<String>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        bundle_hash: Option<String>,
    },
    Read {
        skill_id: String,
        #[arg(long = "path", alias = "subpath")]
        subpath: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        bundle_hash: Option<String>,
    },
    Save {
        skill_id: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    Import {
        src_dir: PathBuf,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    Trust {
        skill_id: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        revoke: bool,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    #[command(visible_alias = "delete")]
    DeleteOverride {
        skill_id: String,
        #[arg(long, default_value = "project")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    Versions {
        skill_id: String,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    Rollback {
        skill_id: String,
        #[arg(long)]
        version: u32,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum AssetAction {
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, short = 'q')]
        query: Option<String>,
    },
    Get {
        id: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        version: Option<String>,
    },
    Save {
        id: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    #[command(visible_alias = "delete")]
    DeleteOverride {
        id: String,
        #[arg(long, default_value = "project")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    Versions {
        id: String,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
    Rollback {
        id: String,
        #[arg(long)]
        version: u32,
        #[arg(long, default_value = "global")]
        layer: String,
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum CapabilityAction {
    Bind {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        scope: String,
        #[arg(long)]
        scope_id: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        prompt_version: Option<String>,
        #[arg(long = "scenario")]
        scenarios: Vec<String>,
        #[arg(long = "add-skill")]
        add_skills: Vec<String>,
        #[arg(long = "disable-skill")]
        disable_skills: Vec<String>,
    },
    Bindings {
        #[arg(long)]
        project: Option<String>,
    },
    Unbind {
        binding_id: String,
    },
    Preview {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(long)]
        bot: Option<String>,
        #[arg(long)]
        task: Option<String>,
    },
}

#[derive(Subcommand)]
enum WorkerAction {
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        orchestration_run_id: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    Get {
        run_id: String,
    },
    Logs {
        run_id: String,
        #[arg(long)]
        follow: bool,
    },
    Cancel {
        run_id: String,
    },
}

#[derive(Subcommand)]
enum InboxAction {
    Send {
        #[arg(long, default_value = "user")]
        scope: String,
        #[arg(long)]
        category: String,
        #[arg(long)]
        payload: String,
        #[arg(long)]
        target_bot: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        sender: Option<String>,
        #[arg(long)]
        pow: Option<String>,
        #[arg(long)]
        priority: Option<i32>,
    },
    List {
        #[arg(long, default_value = "user")]
        scope: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        bot: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    Resolve {
        #[arg(long)]
        id: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        note: Option<String>,
    },
    Ack {
        item_id: Option<String>,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Subcommand)]
enum BbAction {
    Get {
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        key: String,
    },
    Set {
        #[arg(long)]
        namespace: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_version: u64,
        #[arg(long)]
        value: String,
        #[arg(long)]
        by: Option<String>,
    },
    Search {
        #[arg(long)]
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        tier: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum ChatAction {
    Post {
        #[arg(long)]
        content: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value = "main")]
        channel: String,
        #[arg(long)]
        sender: Option<String>,
    },
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value = "main")]
        channel: String,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum BotAction {
    List {
        #[arg(long)]
        project: Option<String>,
    },
    Spawn {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        engine: String,
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(long)]
        nickname: Option<String>,
        #[arg(long)]
        model_slot: Option<String>,
        #[arg(long)]
        safety_mode: Option<String>,
        #[arg(long)]
        no_mcp: bool,
        #[arg(long)]
        bare_profile: Option<bool>,
        #[arg(long)]
        worktree_slug: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
}

#[derive(Subcommand)]
enum TaskAction {
    Create {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        swarm_id: Option<String>,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        race: bool,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long = "allow", alias = "allowlist")]
        write_allowlist: Vec<String>,
        #[arg(long = "dep", alias = "deps")]
        deps: Vec<String>,
        #[arg(long = "scenario")]
        scenarios: Vec<String>,
        #[arg(long = "prompt")]
        prompt_override: Option<String>,
        #[arg(long = "ratchet")]
        ratchets: Vec<String>,
        #[arg(long)]
        spec_key: Option<String>,
        #[arg(long = "race-engine")]
        race_engines: Vec<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        status: Option<String>,
    },
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        include_pow: bool,
    },
    /// Submit structured Proof-of-Work for a Kanban task
    Pow {
        #[arg(long)]
        task: String,
        #[arg(long)]
        command: String,
        #[arg(long, default_value_t = 0)]
        exit_code: i32,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        diff_stat: String,
        #[arg(long)]
        notes: Option<String>,
    },
    Review {
        #[arg(long)]
        task: String,
        #[arg(long)]
        reviewer: Option<String>,
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(long)]
        winner: Option<String>,
        #[arg(long = "blocker")]
        blockers: Vec<String>,
        #[arg(long = "nit")]
        nits: Vec<String>,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
    },
    Adjudicate {
        #[arg(long)]
        task: String,
        #[arg(long, default_value_t = 1)]
        round: u32,
        #[arg(long, alias = "finding")]
        index: usize,
        #[arg(long)]
        accept: bool,
        #[arg(long)]
        drop: bool,
        #[arg(long)]
        decision: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    Ratchets {
        #[arg(long)]
        task: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let paths = match SwarmooPaths::resolve() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("failed to resolve SWARMOO_HOME: {err}");
            return ExitCode::FAILURE;
        }
    };

    if cli.command.is_none() {
        return match swarmoo_gui::run_gui(paths) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err:#}");
                ExitCode::FAILURE
            }
        };
    }

    init_tracing();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("failed to initialize tokio runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(dispatch(paths, cli.command.unwrap())) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
}

async fn dispatch(paths: SwarmooPaths, cmd: Commands) -> Result<i32> {
    match cmd {
        Commands::Tui => {
            swarmoo_tui::run_tui(paths).await?;
            Ok(0)
        }
        Commands::Daemon { action } => match action.unwrap_or(DaemonAction::Run {
            debug_api_port: None,
            debug_api_cors: false,
            debug_api_token: None,
        }) {
            DaemonAction::Run {
                debug_api_port,
                debug_api_cors,
                debug_api_token,
            } => {
                let mut debug_api = swarmoo_daemon::DebugApiConfig::from_env();
                if let Some(port) = debug_api_port {
                    debug_api.port = port;
                }
                if debug_api_cors {
                    debug_api.allow_cors = true;
                }
                if let Some(token) = debug_api_token {
                    let trimmed = token.trim().to_string();
                    debug_api.bearer_token = (!trimmed.is_empty()).then_some(trimmed);
                }
                let options = swarmoo_daemon::DaemonOptions {
                    debug_api,
                    ..Default::default()
                };
                swarmoo_daemon::run_daemon_with_options(paths, options).await?;
                Ok(0)
            }
            DaemonAction::Stop => {
                let resp = IpcClient::request(&paths.ipc_socket(), &IpcRequest::DaemonStop).await?;
                print_response(&resp)
            }
            DaemonAction::Status => {
                match IpcClient::request(&paths.ipc_socket(), &IpcRequest::Ping).await {
                    Ok(resp) if resp.is_ok() => {
                        println!("{}", json!({ "running": true, "socket": paths.ipc_socket() }));
                        Ok(0)
                    }
                    _ => {
                        println!("{}", json!({ "running": false, "socket": paths.ipc_socket() }));
                        Ok(1)
                    }
                }
            }
            DaemonAction::InstallService => {
                let path = swarmoo_daemon::install_service(&paths)?;
                println!("{}", json!({ "installed": path }));
                Ok(0)
            }
            DaemonAction::UninstallService => {
                swarmoo_daemon::uninstall_service(&paths)?;
                println!("{}", json!({ "uninstalled": true }));
                Ok(0)
            }
        },
        Commands::Mcp => {
            swarmoo_mcp::run_stdio_mcp(paths).await?;
            Ok(0)
        }
        Commands::Project { action } => match action {
            ProjectAction::List => send_payload(&paths, &IpcRequest::ProjectList).await,
        },
        Commands::Skill { action } => dispatch_skill(&paths, action).await,
        Commands::Prompt { action } => dispatch_asset(&paths, CapabilityKind::Prompt, action).await,
        Commands::Scenario { action } => {
            dispatch_asset(&paths, CapabilityKind::Scenario, action).await
        }
        Commands::Capability { action } => dispatch_capability(&paths, action).await,
        Commands::Worker { action } => dispatch_worker(&paths, action).await,
        Commands::Inbox { action } => dispatch_inbox(&paths, action).await,
        Commands::Bb { action } => dispatch_bb(&paths, action).await,
        Commands::Chat { action } => dispatch_chat(&paths, action).await,
        Commands::Msg { words } => {
            if words.is_empty() {
                bail!("msg requires message content");
            }
            let ctx = RequestContext::from_env(true);
            let project_id = ctx.resolve_project(None).map_err(anyhow::Error::msg)?;
            let sender_id = ctx
                .resolve_actor(None, "sender_id")
                .map_err(anyhow::Error::msg)?;
            send_payload(
                &paths,
                &IpcRequest::ChatPost {
                    project_id,
                    channel_id: "main".into(),
                    sender_id,
                    content: words.join(" "),
                },
            )
            .await
        }
        Commands::Bot { action } => match action {
            BotAction::List { project } => {
                let ctx = RequestContext::from_env(true);
                let project_id = normalize_all_filter(project.or(ctx.project_id));
                send_payload(&paths, &IpcRequest::BotList { project_id }).await
            }
            BotAction::Spawn {
                project,
                engine,
                role,
                nickname,
                model_slot,
                safety_mode,
                no_mcp,
                bare_profile,
                worktree_slug,
                branch,
            } => {
                let ctx = RequestContext::from_env(true);
                let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
                let role_enum = parse_enum::<BotRole>(&role, "role")?;
                let slot_enum = model_slot
                    .map(|raw| parse_enum::<ModelSlot>(&raw, "model_slot"))
                    .transpose()?
                    .unwrap_or_else(|| role_enum.default_model_slot());
                let safety_enum = safety_mode
                    .map(|raw| parse_enum::<SafetyMode>(&raw, "safety_mode"))
                    .transpose()?;
                send_payload(
                    &paths,
                    &IpcRequest::BotSpawn(BotSpawnSpec {
                        id: None,
                        project_id,
                        nickname,
                        avatar_id: None,
                        engine: parse_enum::<EngineKind>(&engine, "engine")?,
                        role: role_enum,
                        model_slot: slot_enum,
                        safety_mode: safety_enum,
                        account_profile: None,
                        mcp_enabled: !no_mcp,
                        bare_profile: bare_profile.unwrap_or_else(|| role_enum.default_bare_profile()),
                        worktree_slug,
                        branch,
                    }),
                )
                .await
            }
        },
        Commands::Task { action } => dispatch_task(&paths, action).await,
        Commands::Orchestrate { action } => orchestrate::dispatch_orchestrate(&paths, action).await,
        Commands::Goal(args) => orchestrate::dispatch_goal(&paths, args).await,
        Commands::Status { report, bot } => {
            if let Some(state_str) = report {
                let ctx = RequestContext::from_env(false);
                let bot_id = bot
                    .or(ctx.bot_id)
                    .or_else(env_run_id)
                    .context("bot id required (--bot or SWARMOO_BOT_ID)")?;
                let state_hint = parse_enum::<BotState>(&state_str, "state")?;
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::BotHookReport { bot_id, state_hint },
                )
                .await?;
                print_response(&resp)
            } else {
                let resp = IpcClient::request_or_spawn(&paths, &IpcRequest::GetSnapshot).await?;
                print_response(&resp)
            }
        }
        Commands::Shim { tool, args } => shim::run_shim(&paths, &tool, args).await,
    }
}

async fn dispatch_skill(paths: &SwarmooPaths, action: SkillAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        SkillAction::List {
            project,
            bot,
            run,
            bundle_hash,
        } => {
            let req = IpcRequest::SkillListForContext {
                project_id: project.or(ctx.project_id),
                bot_id: bot.or(ctx.bot_id),
                run_id: run.or_else(env_run_id),
                bundle_hash: bundle_hash.or(ctx.bundle_hash),
            };
            send_payload(paths, &req).await
        }
        SkillAction::Read {
            skill_id,
            subpath,
            project,
            bundle_hash,
        } => {
            let caller_id = env_run_id().or(ctx.bot_id);
            let req = IpcRequest::SkillRead {
                skill_id,
                subpath,
                project_id: project.or(ctx.project_id),
                caller_id,
                bundle_hash: bundle_hash.or(ctx.bundle_hash),
            };
            send_payload(paths, &req).await
        }
        SkillAction::Save {
            skill_id,
            file,
            layer,
            project,
            note,
        } => {
            let content = fs::read_to_string(&file)
                .with_context(|| format!("failed to read {}", file.display()))?;
            let req = IpcRequest::CapabilitySave {
                kind: CapabilityKind::Skill,
                id: skill_id,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
                content,
                note,
            };
            send_payload(paths, &req).await
        }
        SkillAction::Import {
            src_dir,
            layer,
            project,
        } => {
            let req = IpcRequest::SkillImportDir {
                src_dir,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
            };
            send_payload(paths, &req).await
        }
        SkillAction::Trust {
            skill_id,
            approve,
            revoke,
            layer,
            project,
        } => {
            let trusted = match (approve, revoke) {
                (true, false) => true,
                (false, true) => false,
                _ => bail!("specify exactly one of --approve or --revoke"),
            };
            let req = IpcRequest::SkillSetScriptTrust {
                skill_id,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
                trusted,
            };
            send_payload(paths, &req).await
        }
        SkillAction::DeleteOverride {
            skill_id,
            layer,
            project,
        } => {
            let req = IpcRequest::CapabilityDeleteOverride {
                kind: CapabilityKind::Skill,
                id: skill_id,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
            };
            send_payload(paths, &req).await
        }
        SkillAction::Versions {
            skill_id,
            layer,
            project,
        } => {
            let req = IpcRequest::CapabilityVersions {
                kind: CapabilityKind::Skill,
                id: skill_id,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
            };
            send_payload(paths, &req).await
        }
        SkillAction::Rollback {
            skill_id,
            version,
            layer,
            project,
        } => {
            let req = IpcRequest::CapabilityRollback {
                kind: CapabilityKind::Skill,
                id: skill_id,
                layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                project_id: project.or(ctx.project_id),
                target_version: version,
            };
            send_payload(paths, &req).await
        }
    }
}

async fn dispatch_asset(
    paths: &SwarmooPaths,
    kind: CapabilityKind,
    action: AssetAction,
) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        AssetAction::List { project, query } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityList {
                    kind: Some(kind),
                    project_id: project.or(ctx.project_id),
                    query,
                },
            )
            .await
        }
        AssetAction::Get {
            id,
            project,
            version,
        } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityGet {
                    kind,
                    id,
                    project_id: project.or(ctx.project_id),
                    version: parse_version_pin(version.as_deref())?,
                },
            )
            .await
        }
        AssetAction::Save {
            id,
            file,
            layer,
            project,
            note,
        } => {
            let content = fs::read_to_string(&file)
                .with_context(|| format!("failed to read {}", file.display()))?;
            send_payload(
                paths,
                &IpcRequest::CapabilitySave {
                    kind,
                    id,
                    layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                    project_id: project.or(ctx.project_id),
                    content,
                    note,
                },
            )
            .await
        }
        AssetAction::DeleteOverride { id, layer, project } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityDeleteOverride {
                    kind,
                    id,
                    layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                    project_id: project.or(ctx.project_id),
                },
            )
            .await
        }
        AssetAction::Versions { id, layer, project } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityVersions {
                    kind,
                    id,
                    layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                    project_id: project.or(ctx.project_id),
                },
            )
            .await
        }
        AssetAction::Rollback {
            id,
            version,
            layer,
            project,
        } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityRollback {
                    kind,
                    id,
                    layer: parse_enum::<AssetLayer>(&layer, "layer")?,
                    project_id: project.or(ctx.project_id),
                    target_version: version,
                },
            )
            .await
        }
    }
}

async fn dispatch_capability(paths: &SwarmooPaths, action: CapabilityAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        CapabilityAction::Bind {
            id,
            scope,
            scope_id,
            project,
            prompt,
            prompt_version,
            scenarios,
            add_skills,
            disable_skills,
        } => {
            let resolved_proj = project.or(ctx.project_id);
            let binding_scope = match scope.to_ascii_lowercase().as_str() {
                "global" => BindingScope::Global,
                "project" => {
                    let pid = scope_id
                        .or_else(|| resolved_proj.clone())
                        .context("--scope project requires --scope-id or --project")?;
                    BindingScope::Project(pid)
                }
                "role" => {
                    let r = scope_id.context("--scope role requires --scope-id <role>")?;
                    BindingScope::Role(parse_enum::<BotRole>(&r, "role")?)
                }
                "bot" => BindingScope::Bot(
                    scope_id.context("--scope bot requires --scope-id <bot_id>")?,
                ),
                "task" => BindingScope::Task(
                    scope_id.context("--scope task requires --scope-id <task_id>")?,
                ),
                other => bail!("invalid scope `{other}` (expected global|project|role|bot|task)"),
            };
            let mut skill_ops = Vec::new();
            for raw in add_skills {
                skill_ops.push(parse_add_skill(&raw)?);
            }
            for skill_id in disable_skills {
                skill_ops.push(SkillBindingEntry {
                    skill_id,
                    op: BindOp::Disable,
                });
            }
            let now_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let binding = CapabilityBinding {
                id: id.unwrap_or_else(|| format!("bind-{now_ns}")),
                project_id: match &binding_scope {
                    BindingScope::Global => String::new(),
                    BindingScope::Project(pid) => pid.clone(),
                    _ => resolved_proj.unwrap_or_default(),
                },
                scope: binding_scope,
                prompt_override: prompt,
                prompt_version: parse_version_pin(prompt_version.as_deref())?,
                scenarios,
                skill_ops,
                updated_at: (now_ns / 1_000_000_000) as i64,
            };
            send_payload(paths, &IpcRequest::CapabilityBindingUpsert(binding)).await
        }
        CapabilityAction::Bindings { project } => {
            send_payload(
                paths,
                &IpcRequest::CapabilityBindingList {
                    project_id: normalize_all_filter(project.or(ctx.project_id)),
                },
            )
            .await
        }
        CapabilityAction::Unbind { binding_id } => {
            send_payload(paths, &IpcRequest::CapabilityBindingDelete { binding_id }).await
        }
        CapabilityAction::Preview {
            project,
            role,
            bot,
            task,
        } => {
            let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
            let task_spec = if let Some(tid) = task {
                let resp = IpcClient::request_or_spawn(
                    paths,
                    &IpcRequest::TaskList {
                        project_id: Some(project_id.clone()),
                        status: None,
                        lane: None,
                        task_id: Some(tid.clone()),
                        limit: Some(1),
                    },
                )
                .await?;
                match resp {
                    IpcResponse::Tasks(mut tasks) if !tasks.is_empty() => {
                        let t = tasks.remove(0);
                        Some(Box::new(TaskSpec {
                            id: Some(t.id),
                            project_id: t.project_id,
                            swarm_id: t.swarm_id,
                            title: t.title,
                            description: t.description,
                            deps: t.deps,
                            lane: t.lane,
                            execution_mode: t.execution_mode,
                            scope: Some(t.scope),
                            write_allowlist: t.write_allowlist,
                            scenarios: t.scenarios,
                            prompt_override: t.prompt_override,
                            skill_ops: t.skill_ops,
                            ratchets: t.ratchets,
                            spec_key: t.spec_key,
                            race_engines: t.race_engines,
                            assignee_bot_id: t.assignee_bot_id,
                            actor_id: None,
                            branch: t.branch,
                            status: Some(t.status),
                        }))
                    }
                    _ => bail!("task not found: {tid}"),
                }
            } else {
                None
            };
            send_payload(
                paths,
                &IpcRequest::CapabilityPreview {
                    project_id,
                    role: parse_enum::<BotRole>(&role, "role")?,
                    bot_id: bot,
                    task_spec,
                },
            )
            .await
        }
    }
}

async fn dispatch_worker(paths: &SwarmooPaths, action: WorkerAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        WorkerAction::List {
            project,
            task,
            orchestration_run_id,
            status,
            limit,
        } => {
            let status_enum = status
                .map(|raw| parse_enum::<WorkerRunStatus>(&raw, "status"))
                .transpose()?;
            send_payload(
                paths,
                &IpcRequest::WorkerRunList {
                    project_id: normalize_all_filter(project.or(ctx.project_id)),
                    task_id: task,
                    orchestration_run_id,
                    status: status_enum,
                    limit: Some(limit.unwrap_or(DEFAULT_LIST_LIMIT)),
                },
            )
            .await
        }
        WorkerAction::Get { run_id } => {
            send_payload(paths, &IpcRequest::WorkerRunGet { run_id }).await
        }
        WorkerAction::Logs { run_id, follow } => {
            let log_path = paths.worker_logs_dir().join(format!("{run_id}.jsonl"));
            if !log_path.is_file() {
                bail!("worker log not found: {}", log_path.display());
            }
            let mut file = fs::File::open(&log_path)
                .with_context(|| format!("failed to open {}", log_path.display()))?;
            let mut pos = 0u64;
            loop {
                file.seek(SeekFrom::Start(pos))?;
                let mut reader = BufReader::new(&file);
                let mut line = String::new();
                while reader.read_line(&mut line)? > 0 {
                    print!("{line}");
                    pos += line.len() as u64;
                    line.clear();
                }
                if !follow {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Ok(0)
        }
        WorkerAction::Cancel { run_id } => {
            send_payload(paths, &IpcRequest::WorkerRunCancel { run_id }).await
        }
    }
}

async fn dispatch_inbox(paths: &SwarmooPaths, action: InboxAction) -> Result<i32> {
    let ctx = RequestContext::from_env(false);
    match action {
        InboxAction::Send {
            scope,
            category,
            payload,
            target_bot,
            project,
            sender,
            pow,
            priority,
        } => {
            let scope_enum = parse_enum::<InboxScope>(&scope, "scope")?;
            let resolved_priority = ctx.resolve_inbox_priority(scope_enum, priority);
            let item = InboxNew {
                scope: scope_enum,
                target_bot_id: target_bot,
                project_id: project.or(ctx.project_id),
                sender_bot_id: sender.or(ctx.bot_id),
                category: parse_enum::<InboxCategory>(&category, "category")?,
                payload_json: payload,
                pow_evidence_json: pow,
                priority: resolved_priority,
            };
            let resp = IpcClient::request_or_spawn(paths, &IpcRequest::InboxSend(item)).await?;
            print_response(&resp)
        }
        InboxAction::List {
            scope,
            project,
            bot,
            status,
            limit,
        } => {
            let status_enum = status
                .map(|raw| parse_enum::<InboxStatus>(&raw, "status"))
                .transpose()?;
            let req = IpcRequest::InboxList {
                scope,
                project_id: normalize_all_filter(project.or(ctx.project_id)),
                bot_id: bot,
                status: status_enum,
                limit: Some(limit.unwrap_or(DEFAULT_LIST_LIMIT)),
            };
            let resp = IpcClient::request_or_spawn(paths, &req).await?;
            if !resp.is_ok() {
                return print_response(&resp);
            }
            let mut val = resp.to_payload_json();
            if let Some(arr) = val.as_array_mut() {
                for item in arr {
                    if item.get("status").and_then(Value::as_str) != Some("pending")
                        && let Some(obj) = item.as_object_mut()
                    {
                        obj.remove("pow_evidence_json");
                    }
                }
            }
            println!("{}", serde_json::to_string(&val)?);
            Ok(0)
        }
        InboxAction::Resolve {
            id,
            approve,
            reject,
            note,
        } => {
            let approved = match (approve, reject) {
                (true, false) => true,
                (false, true) => false,
                _ => bail!("specify exactly one of --approve or --reject"),
            };
            let resp = IpcClient::request_or_spawn(
                paths,
                &IpcRequest::InboxResolve {
                    item_id: id,
                    approved,
                    note,
                },
            )
            .await?;
            print_response(&resp)
        }
        InboxAction::Ack {
            item_id,
            id,
            approve,
            reject,
            note,
        } => {
            if approve && reject {
                bail!("specify at most one of --approve or --reject");
            }
            let item_id = match (item_id, id) {
                (Some(p), None) => p,
                (None, Some(f)) => f,
                (Some(_), Some(_)) => {
                    bail!("specify item id either positionally or via --id, not both")
                }
                (None, None) => {
                    bail!("missing inbox item id (pass <ITEM_ID> or --id <ITEM_ID>)")
                }
            };
            let resp = IpcClient::request_or_spawn(
                paths,
                &IpcRequest::InboxResolve {
                    item_id,
                    approved: !reject,
                    note,
                },
            )
            .await?;
            print_response(&resp)
        }
    }
}

async fn dispatch_bb(paths: &SwarmooPaths, action: BbAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        BbAction::Get {
            namespace,
            project,
            key,
        } => {
            let ns = ctx
                .resolve_bb_namespace(namespace, project)
                .map_err(anyhow::Error::msg)?;
            send_payload(paths, &IpcRequest::BbGet { namespace: ns, key }).await
        }
        BbAction::Set {
            namespace,
            key,
            expected_version,
            value,
            by,
        } => {
            let updated_by = ctx
                .resolve_actor(by, "updated_by")
                .map_err(anyhow::Error::msg)?;
            send_payload(
                paths,
                &IpcRequest::BbCasSet {
                    namespace,
                    key,
                    expected_version,
                    value_json: value,
                    updated_by,
                },
            )
            .await
        }
        BbAction::Search {
            query,
            project,
            tier,
            limit,
        } => {
            let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
            send_payload(
                paths,
                &IpcRequest::BbSearch {
                    project_id,
                    query,
                    tier,
                    limit,
                },
            )
            .await
        }
    }
}

async fn dispatch_chat(paths: &SwarmooPaths, action: ChatAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        ChatAction::Post {
            content,
            project,
            channel,
            sender,
        } => {
            let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
            let sender_id = ctx
                .resolve_actor(sender, "sender_id")
                .map_err(anyhow::Error::msg)?;
            send_payload(
                paths,
                &IpcRequest::ChatPost {
                    project_id,
                    channel_id: channel,
                    sender_id,
                    content,
                },
            )
            .await
        }
        ChatAction::List {
            project,
            channel,
            limit,
        } => {
            let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
            send_payload(
                paths,
                &IpcRequest::ChatList {
                    project_id,
                    channel_id: channel,
                    limit,
                },
            )
            .await
        }
    }
}

async fn dispatch_task(paths: &SwarmooPaths, action: TaskAction) -> Result<i32> {
    let ctx = RequestContext::from_env(true);
    match action {
        TaskAction::Create {
            id,
            project,
            swarm_id,
            title,
            description,
            lane,
            race,
            scope,
            write_allowlist,
            deps,
            scenarios,
            prompt_override,
            ratchets,
            spec_key,
            race_engines,
            assignee,
            branch,
            status,
        } => {
            let project_id = ctx.resolve_project(project).map_err(anyhow::Error::msg)?;
            let lane_enum = lane
                .map(|raw| parse_enum::<RiskLane>(&raw, "lane"))
                .transpose()?
                .unwrap_or_default();
            let status_enum = status
                .map(|raw| parse_enum::<TaskStatus>(&raw, "status"))
                .transpose()?;
            let parsed_ratchets = ratchets
                .iter()
                .map(|raw| parse_ratchet_spec(raw))
                .collect::<Result<Vec<_>>>()?;
            let parsed_race_engines = race_engines
                .iter()
                .map(|raw| parse_enum::<EngineKind>(raw, "race_engine"))
                .collect::<Result<Vec<_>>>()?;
            send_payload(
                paths,
                &IpcRequest::TaskUpsert(TaskSpec {
                    id,
                    project_id,
                    swarm_id,
                    title,
                    description,
                    deps,
                    lane: lane_enum,
                    execution_mode: if race {
                        TaskExecutionMode::Race
                    } else {
                        TaskExecutionMode::Single
                    },
                    scope,
                    write_allowlist,
                    scenarios,
                    prompt_override,
                    skill_ops: Vec::new(),
                    ratchets: parsed_ratchets,
                    spec_key,
                    race_engines: parsed_race_engines,
                    assignee_bot_id: assignee,
                    actor_id: env_run_id().or(ctx.bot_id).or_else(|| {
                        std::env::var("SWARMOO_BUNDLE_HASH")
                            .ok()
                            .filter(|s| !s.trim().is_empty())
                            .map(|_| "worker-untrusted".into())
                    }),
                    branch,
                    status: status_enum,
                }),
            )
            .await
        }
        TaskAction::List {
            project,
            status,
            lane,
            task,
            limit,
            include_pow,
        } => {
            let status_enum = status
                .map(|raw| parse_enum::<TaskStatus>(&raw, "status"))
                .transpose()?;
            let lane_enum = lane
                .map(|raw| parse_enum::<RiskLane>(&raw, "lane"))
                .transpose()?;
            let req = IpcRequest::TaskList {
                project_id: normalize_all_filter(project.or(ctx.project_id)),
                status: status_enum,
                lane: lane_enum,
                task_id: task.clone(),
                limit: Some(limit.unwrap_or(DEFAULT_LIST_LIMIT)),
            };
            let resp = IpcClient::request_or_spawn(paths, &req).await?;
            if !resp.is_ok() {
                return print_response(&resp);
            }
            let mut val = resp.to_payload_json();
            if !include_pow && task.is_none()
                && let Some(arr) = val.as_array_mut()
            {
                for item in arr {
                    if item.get("status").and_then(Value::as_str) == Some("done")
                        && let Some(obj) = item.as_object_mut()
                    {
                        obj.remove("pow_evidence_json");
                    }
                }
            }
            println!("{}", serde_json::to_string(&val)?);
            Ok(0)
        }
        TaskAction::Pow {
            task,
            command,
            exit_code,
            summary,
            diff_stat,
            notes,
        } => {
            send_payload(
                paths,
                &IpcRequest::TaskSubmitPow {
                    task_id: task,
                    pow: PowEvidence {
                        commands: vec![PowCommandResult {
                            command,
                            exit_code,
                            summary,
                        }],
                        diff_stat,
                        notes,
                        ratchets: Vec::new(),
                    },
                },
            )
            .await
        }
        TaskAction::Review {
            task,
            reviewer,
            summary,
            winner,
            blockers,
            nits,
            approve,
            reject,
        } => {
            if approve && reject {
                bail!("specify at most one of --approve or --reject");
            }
            let mut findings = Vec::new();
            for raw in blockers {
                findings.push(parse_blocker_finding(&raw)?);
            }
            for raw in nits {
                findings.push(parse_nit_finding(&raw));
            }
            if reject && findings.iter().all(|f| f.severity != ReviewSeverity::Blocker) {
                bail!("--reject requires at least one --blocker \"<file>:<line>:<rationale>\"");
            }
            validate_review_findings(&findings).map_err(anyhow::Error::msg)?;
            let reviewer_id = reviewer.or_else(env_run_id).or(ctx.bot_id);
            send_payload(
                paths,
                &IpcRequest::TaskReviewSubmit {
                    task_id: task,
                    reviewer_id,
                    winner_candidate: winner,
                    summary,
                    findings,
                },
            )
            .await
        }
        TaskAction::Adjudicate {
            task,
            round,
            index,
            accept,
            drop,
            decision,
            note,
        } => {
            let adjudication = match (accept, drop, decision.as_deref()) {
                (true, false, None) => FindingAdjudication::Accept,
                (false, true, None) => FindingAdjudication::Drop,
                (false, false, Some(d)) => parse_enum::<FindingAdjudication>(d, "decision")?,
                _ => bail!("specify exactly one of --accept, --drop, or --decision accept|drop"),
            };
            send_payload(
                paths,
                &IpcRequest::TaskAdjudicateFinding {
                    task_id: task,
                    round,
                    finding_index: index,
                    adjudication,
                    note,
                },
            )
            .await
        }
        TaskAction::Ratchets { task } => {
            send_payload(paths, &IpcRequest::TaskRunRatchets { task_id: task }).await
        }
    }
}

fn parse_version_pin(raw: Option<&str>) -> Result<VersionPin> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("latest") => Ok(VersionPin::Latest),
        Some(s) => {
            let stripped = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
            let n: u32 = stripped
                .parse()
                .with_context(|| format!("invalid version pin `{s}` (expected latest or <N>)"))?;
            Ok(VersionPin::Pinned(n))
        }
    }
}

fn parse_add_skill(raw: &str) -> Result<SkillBindingEntry> {
    let (id_mode, version) = match raw.split_once("@v") {
        Some((left, ver)) => (left, parse_version_pin(Some(ver))?),
        None => (raw, VersionPin::Latest),
    };
    let (skill_id, mode) = match id_mode.split_once(':') {
        Some((id, m)) => (
            id.trim().to_string(),
            parse_enum::<SkillActivationMode>(m.trim(), "skill mode")?,
        ),
        None => (id_mode.trim().to_string(), SkillActivationMode::OnDemand),
    };
    if skill_id.is_empty() {
        bail!("empty skill id in `{raw}`");
    }
    Ok(SkillBindingEntry {
        skill_id,
        op: BindOp::Add { mode, version },
    })
}

fn parse_ratchet_spec(raw: &str) -> Result<RatchetSpec> {
    let (id, cmd) = raw
        .split_once(':')
        .with_context(|| format!("invalid --ratchet `{raw}` (expected <id>:<command>)"))?;
    let id = id.trim();
    let cmd = cmd.trim();
    if id.is_empty() || cmd.is_empty() {
        bail!("invalid --ratchet `{raw}`: id and command must be non-empty");
    }
    Ok(RatchetSpec {
        id: id.to_string(),
        command: "sh".into(),
        args: vec!["-c".into(), cmd.to_string()],
        timeout_secs: swarmoo_core::default_ratchet_timeout_secs(),
        working_subdir: None,
    })
}

fn parse_blocker_finding(raw: &str) -> Result<ReviewFinding> {
    let mut parts = raw.splitn(3, ':');
    let file = parts.next().map(str::trim).unwrap_or("");
    let line_str = parts.next().map(str::trim).unwrap_or("");
    let rationale = parts.next().map(str::trim).unwrap_or("");
    let line: u32 = line_str.parse().with_context(|| {
        format!("invalid --blocker `{raw}` (expected \"<file>:<line>:<rationale>\")")
    })?;
    if file.is_empty() || line == 0 || rationale.is_empty() {
        bail!("invalid --blocker `{raw}`: file, line >= 1, and rationale are all required");
    }
    Ok(ReviewFinding {
        severity: ReviewSeverity::Blocker,
        file: Some(file.to_string()),
        line: Some(line),
        rationale: rationale.to_string(),
        adjudication: Some(FindingAdjudication::Accept),
        adjudication_note: None,
    })
}

fn parse_nit_finding(raw: &str) -> ReviewFinding {
    let trimmed = raw.trim();
    let mut parts = trimmed.splitn(3, ':');
    if let (Some(file), Some(line_s), Some(rat)) = (parts.next(), parts.next(), parts.next())
        && !file.trim().is_empty()
        && let Ok(line) = line_s.trim().parse::<u32>()
        && line > 0
        && !rat.trim().is_empty()
    {
        return ReviewFinding {
            severity: ReviewSeverity::Nit,
            file: Some(file.trim().to_string()),
            line: Some(line),
            rationale: rat.trim().to_string(),
            adjudication: None,
            adjudication_note: None,
        };
    }
    ReviewFinding {
        severity: ReviewSeverity::Nit,
        file: None,
        line: None,
        rationale: trimmed.to_string(),
        adjudication: None,
        adjudication_note: None,
    }
}

pub(crate) fn normalize_all_filter(project: Option<String>) -> Option<String> {
    project.filter(|p| {
        let trimmed = p.trim();
        !trimmed.is_empty() && trimmed != "all" && trimmed != "*"
    })
}

pub(crate) async fn send_payload(paths: &SwarmooPaths, req: &IpcRequest) -> Result<i32> {
    let resp = IpcClient::request_or_spawn(paths, req).await?;
    if !resp.is_ok() {
        return print_response(&resp);
    }
    println!("{}", serde_json::to_string(&resp.to_payload_json())?);
    Ok(0)
}

fn env_run_id() -> Option<String> {
    std::env::var("SWARMOO_RUN_ID").ok().filter(|s| !s.is_empty())
}

pub(crate) fn parse_enum<T: serde::de::DeserializeOwned>(raw: &str, label: &str) -> Result<T> {
    let quoted = serde_json::to_string(raw)?;
    serde_json::from_str(&quoted).with_context(|| format!("invalid {label}: `{raw}`"))
}

fn print_response(resp: &IpcResponse) -> Result<i32> {
    println!("{}", serde_json::to_string(resp)?);
    Ok(match resp {
        IpcResponse::ShimVerdict { allow: true, .. } => 0,
        IpcResponse::ShimVerdict { allow: false, .. } => 126,
        IpcResponse::CasConflict { .. } => 2,
        IpcResponse::Error { .. } => 1,
        _ => 0,
    })
}
