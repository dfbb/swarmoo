mod shim;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;
use swarmoo_core::{
    BotRole, BotState, CollabContext, CollabOp, EngineKind, InboxCategory, InboxScope, IpcClient,
    IpcRequest, IpcResponse, ModelSlot, PRIORITY_HUMAN, PowCommandResult, PowEvidence, PostFilter,
    SafetyMode, SwarmooPaths, TaskStatus, project_response,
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
    /// Run minimal 7-tool stdio MCP server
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
    /// List or spawn bots in a project
    Bot {
        #[command(subcommand)]
        action: BotAction,
    },
    /// List Swarmoo projects for cross-project discovery
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Create, list, submit Proof-of-Work, or review Kanban tasks
    Task {
        #[command(subcommand)]
        action: TaskAction,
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
        #[arg(long)]
        deps: Vec<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        reviewer: Option<String>,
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
        approve: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long, default_value = "")]
        findings: String,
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

    // Launch native desktop GUI directly on the main thread when no subcommand is given.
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
            ProjectAction::List => run_collab_op(&paths, CollabOp::ProjectList, true).await,
        },
        Commands::Inbox { action } => match action {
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
                let op = CollabOp::InboxSend {
                    scope: parse_enum::<InboxScope>(&scope, "scope")?,
                    target_bot_id: target_bot,
                    project_id: project,
                    sender_id: sender,
                    category: parse_enum::<InboxCategory>(&category, "category")?,
                    payload_json: payload,
                    pow_evidence_json: pow,
                    priority,
                };
                run_collab_op(&paths, op, false).await
            }
            InboxAction::List {
                scope,
                project,
                bot,
                status,
                limit,
            } => {
                let status_enum = status
                    .map(|raw| parse_enum::<swarmoo_core::InboxStatus>(&raw, "status"))
                    .transpose()?;
                let op = CollabOp::InboxList {
                    scope,
                    project_id: project,
                    bot_id: bot,
                    status: status_enum,
                    limit,
                };
                run_collab_op(&paths, op, false).await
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
                let op = CollabOp::InboxResolve {
                    item_id: id,
                    approved,
                    note,
                };
                run_collab_op(&paths, op, false).await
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
                let op = CollabOp::InboxResolve {
                    item_id,
                    approved: !reject,
                    note,
                };
                run_collab_op(&paths, op, false).await
            }
        },
        Commands::Bb { action } => match action {
            BbAction::Get {
                namespace,
                project,
                key,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::BbGet {
                        namespace,
                        project_id: project,
                        key,
                    },
                    true,
                )
                .await
            }
            BbAction::Set {
                namespace,
                key,
                expected_version,
                value,
                by,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::BbCasSet {
                        namespace,
                        key,
                        expected_version,
                        value_json: value,
                        updated_by: by,
                    },
                    true,
                )
                .await
            }
            BbAction::Search {
                query,
                project,
                tier,
                limit,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::BbSearch {
                        project_id: project,
                        query,
                        tier,
                        limit: Some(limit),
                    },
                    true,
                )
                .await
            }
        },
        Commands::Chat { action } => match action {
            ChatAction::Post {
                content,
                project,
                channel,
                sender,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::ChatPost {
                        project_id: project,
                        channel_id: Some(channel),
                        sender_id: sender,
                        content,
                    },
                    true,
                )
                .await
            }
            ChatAction::List {
                project,
                channel,
                limit,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::ChatList {
                        project_id: project,
                        channel_id: Some(channel),
                        limit: Some(limit),
                    },
                    true,
                )
                .await
            }
        },
        Commands::Msg { words } => {
            if words.is_empty() {
                bail!("msg requires message content");
            }
            let _ = PRIORITY_HUMAN;
            run_collab_op(
                &paths,
                CollabOp::ChatPost {
                    project_id: None,
                    channel_id: Some("main".into()),
                    sender_id: None,
                    content: words.join(" "),
                },
                true,
            )
            .await
        }
        Commands::Bot { action } => match action {
            BotAction::List { project } => {
                run_collab_op(&paths, CollabOp::BotList { project_id: project }, true).await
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
                let slot_enum = model_slot
                    .map(|raw| parse_enum::<ModelSlot>(&raw, "model_slot"))
                    .transpose()?;
                let safety_enum = safety_mode
                    .map(|raw| parse_enum::<SafetyMode>(&raw, "safety_mode"))
                    .transpose()?;
                run_collab_op(
                    &paths,
                    CollabOp::BotSpawn {
                        project_id: project,
                        engine: parse_enum::<EngineKind>(&engine, "engine")?,
                        role: Some(parse_enum::<BotRole>(&role, "role")?),
                        nickname,
                        model_slot: slot_enum,
                        safety_mode: safety_enum,
                        mcp_enabled: Some(!no_mcp),
                        bare_profile,
                        worktree_slug,
                        branch,
                    },
                    true,
                )
                .await
            }
        },
        Commands::Task { action } => match action {
            TaskAction::Create {
                id,
                project,
                swarm_id,
                title,
                deps,
                assignee,
                reviewer,
                branch,
                status,
            } => {
                let status_enum = status
                    .map(|raw| parse_enum::<TaskStatus>(&raw, "status"))
                    .transpose()?;
                run_collab_op(
                    &paths,
                    CollabOp::TaskCreate {
                        id,
                        project_id: project,
                        swarm_id,
                        title,
                        deps,
                        assignee_bot_id: assignee,
                        reviewer_bot_id: reviewer,
                        branch,
                        status: status_enum,
                    },
                    true,
                )
                .await
            }
            TaskAction::List {
                project,
                status,
                task,
                limit,
                include_pow,
            } => {
                let status_enum = status
                    .map(|raw| parse_enum::<TaskStatus>(&raw, "status"))
                    .transpose()?;
                run_collab_op(
                    &paths,
                    CollabOp::TaskList {
                        project_id: project,
                        status: status_enum,
                        task_id: task,
                        limit,
                        include_pow,
                    },
                    true,
                )
                .await
            }
            TaskAction::Pow {
                task,
                command,
                exit_code,
                summary,
                diff_stat,
                notes,
            } => {
                run_collab_op(
                    &paths,
                    CollabOp::TaskSubmitPow {
                        task_id: task,
                        pow: PowEvidence {
                            commands: vec![PowCommandResult {
                                command,
                                exit_code,
                                summary,
                            }],
                            diff_stat,
                            notes,
                        },
                    },
                    true,
                )
                .await
            }
            TaskAction::Review {
                task,
                approve,
                reject,
                findings,
            } => {
                let approved = match (approve, reject) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => bail!("specify exactly one of --approve or --reject"),
                };
                run_collab_op(
                    &paths,
                    CollabOp::TaskReview {
                        task_id: task,
                        approved,
                        findings,
                    },
                    true,
                )
                .await
            }
        },
        Commands::Status { report, bot } => {
            if let Some(state_str) = report {
                let bot_id = bot
                    .or_else(env_bot_id)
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

async fn run_collab_op(
    paths: &SwarmooPaths,
    op: CollabOp,
    allow_human_fallback: bool,
) -> Result<i32> {
    let ctx = CollabContext {
        project_id: env_project_id(),
        bot_id: env_bot_id(),
        allow_human_fallback,
    };
    let (req, filter) = op.plan_ipc(&ctx).map_err(anyhow::Error::msg)?;
    let resp = IpcClient::request_or_spawn(paths, &req).await?;
    if matches!(filter, PostFilter::None) || !resp.is_ok() {
        return print_response(&resp);
    }
    println!("{}", serde_json::to_string(&project_response(resp, filter))?);
    Ok(0)
}

fn env_bot_id() -> Option<String> {
    std::env::var("SWARMOO_BOT_ID").ok().filter(|s| !s.is_empty())
}

fn env_project_id() -> Option<String> {
    std::env::var("SWARMOO_PROJECT_ID")
        .ok()
        .filter(|s| !s.is_empty())
}

fn parse_enum<T: serde::de::DeserializeOwned>(raw: &str, label: &str) -> Result<T> {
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
