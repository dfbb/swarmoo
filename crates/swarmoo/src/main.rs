mod shim;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;
use swarmoo_core::{
    BotRole, BotSpawnSpec, BotState, EngineKind, InboxCategory, InboxNew, InboxScope, IpcClient,
    IpcRequest, IpcResponse, ModelSlot, PRIORITY_ADMIN, PRIORITY_HUMAN, PRIORITY_WORKER,
    PowCommandResult, PowEvidence, SafetyMode, SwarmooPaths, TaskSpec, TaskStatus,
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
}

#[derive(Subcommand)]
enum BbAction {
    Get {
        #[arg(long)]
        namespace: String,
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
        Commands::Inbox { action } => match action {
            InboxAction::Send {
                scope,
                category,
                payload,
                target_bot,
                project,
                pow,
                priority,
            } => {
                let scope_enum = parse_enum::<InboxScope>(&scope, "scope")?;
                let cat_enum = parse_enum::<InboxCategory>(&category, "category")?;
                let project_id = project.or_else(env_project_id);
                let prio = priority.unwrap_or(match scope_enum {
                    InboxScope::User => PRIORITY_ADMIN,
                    InboxScope::Bot => PRIORITY_WORKER,
                });
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::InboxSend(InboxNew {
                        scope: scope_enum,
                        target_bot_id: target_bot,
                        project_id,
                        category: cat_enum,
                        payload_json: payload,
                        pow_evidence_json: pow,
                        priority: prio,
                    }),
                )
                .await?;
                print_response(&resp)
            }
            InboxAction::List {
                scope,
                project,
                bot,
            } => {
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::InboxList {
                        scope,
                        project_id: project.or_else(env_project_id),
                        bot_id: bot.or_else(env_bot_id),
                    },
                )
                .await?;
                print_response(&resp)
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
                    &paths,
                    &IpcRequest::InboxResolve {
                        item_id: id,
                        approved,
                        note,
                    },
                )
                .await?;
                print_response(&resp)
            }
        },
        Commands::Bb { action } => match action {
            BbAction::Get { namespace, key } => {
                let resp =
                    IpcClient::request_or_spawn(&paths, &IpcRequest::BbGet { namespace, key })
                        .await?;
                print_response(&resp)
            }
            BbAction::Set {
                namespace,
                key,
                expected_version,
                value,
                by,
            } => {
                let updated_by = by
                    .or_else(env_bot_id)
                    .unwrap_or_else(|| "human".to_string());
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::BbCasSet {
                        namespace,
                        key,
                        expected_version,
                        value_json: value,
                        updated_by,
                    },
                )
                .await?;
                print_response(&resp)
            }
            BbAction::Search {
                query,
                project,
                tier,
                limit,
            } => {
                let project_id = project
                    .or_else(env_project_id)
                    .context("project id required (--project or SWARMOO_PROJECT_ID)")?;
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::BbSearch {
                        project_id,
                        query,
                        tier,
                        limit,
                    },
                )
                .await?;
                print_response(&resp)
            }
        },
        Commands::Chat { action } => match action {
            ChatAction::Post {
                content,
                project,
                channel,
                sender,
            } => {
                let project_id = project
                    .or_else(env_project_id)
                    .context("project id required (--project or SWARMOO_PROJECT_ID)")?;
                let sender_id = sender
                    .or_else(env_bot_id)
                    .unwrap_or_else(|| "human".to_string());
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::ChatPost {
                        project_id,
                        channel_id: channel,
                        sender_id,
                        content,
                    },
                )
                .await?;
                print_response(&resp)
            }
            ChatAction::List {
                project,
                channel,
                limit,
            } => {
                let project_id = project
                    .or_else(env_project_id)
                    .context("project id required (--project or SWARMOO_PROJECT_ID)")?;
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::ChatList {
                        project_id,
                        channel_id: channel,
                        limit,
                    },
                )
                .await?;
                print_response(&resp)
            }
        },
        Commands::Msg { words } => {
            if words.is_empty() {
                bail!("msg requires message content");
            }
            let project_id = env_project_id()
                .context("SWARMOO_PROJECT_ID required for swarmoo msg")?;
            let sender_id = env_bot_id().unwrap_or_else(|| "human".to_string());
            let content = words.join(" ");
            let resp = IpcClient::request_or_spawn(
                &paths,
                &IpcRequest::ChatPost {
                    project_id,
                    channel_id: "main".into(),
                    sender_id,
                    content,
                },
            )
            .await?;
            let _ = PRIORITY_HUMAN;
            print_response(&resp)
        }
        Commands::Bot { action } => match action {
            BotAction::List { project } => {
                let project_id = project.or_else(env_project_id);
                let resp = IpcClient::request_or_spawn(&paths, &IpcRequest::GetSnapshot).await?;
                match resp {
                    IpcResponse::Snapshot(snap) => {
                        let bots: Vec<_> = snap
                            .bots
                            .into_iter()
                            .filter(|b| project_id.as_deref().is_none_or(|p| b.project_id == p))
                            .collect();
                        println!("{}", serde_json::to_string(&bots)?);
                        Ok(0)
                    }
                    other => print_response(&other),
                }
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
                let project_id = project
                    .or_else(env_project_id)
                    .context("project id required (--project or SWARMOO_PROJECT_ID)")?;
                let engine_enum = parse_enum::<EngineKind>(&engine, "engine")?;
                let role_enum = parse_enum::<BotRole>(&role, "role")?;
                let slot_enum = match model_slot {
                    Some(raw) => parse_enum::<ModelSlot>(&raw, "model_slot")?,
                    None => role_enum.default_model_slot(),
                };
                let safety_enum = safety_mode
                    .map(|raw| parse_enum::<SafetyMode>(&raw, "safety_mode"))
                    .transpose()?;
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::BotSpawn(BotSpawnSpec {
                        id: None,
                        project_id,
                        nickname,
                        avatar_id: None,
                        engine: engine_enum,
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
                .await?;
                print_response(&resp)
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
                let project_id = project
                    .or_else(env_project_id)
                    .context("project id required (--project or SWARMOO_PROJECT_ID)")?;
                let status_enum = status
                    .map(|raw| parse_enum::<TaskStatus>(&raw, "status"))
                    .transpose()?;
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::TaskUpsert(TaskSpec {
                        id,
                        project_id,
                        swarm_id,
                        title,
                        deps,
                        assignee_bot_id: assignee,
                        reviewer_bot_id: reviewer,
                        branch,
                        status: status_enum,
                    }),
                )
                .await?;
                print_response(&resp)
            }
            TaskAction::List { project } => {
                let project_id = project.or_else(env_project_id);
                let resp = IpcClient::request_or_spawn(&paths, &IpcRequest::GetSnapshot).await?;
                match resp {
                    IpcResponse::Snapshot(snap) => {
                        let tasks: Vec<_> = snap
                            .tasks
                            .into_iter()
                            .filter(|t| project_id.as_deref().is_none_or(|p| t.project_id == p))
                            .collect();
                        println!("{}", serde_json::to_string(&tasks)?);
                        Ok(0)
                    }
                    other => print_response(&other),
                }
            }
            TaskAction::Pow {
                task,
                command,
                exit_code,
                summary,
                diff_stat,
                notes,
            } => {
                let resp = IpcClient::request_or_spawn(
                    &paths,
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
                        },
                    },
                )
                .await?;
                print_response(&resp)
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
                let resp = IpcClient::request_or_spawn(
                    &paths,
                    &IpcRequest::TaskReviewVerdict {
                        task_id: task,
                        approved,
                        findings,
                    },
                )
                .await?;
                print_response(&resp)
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
