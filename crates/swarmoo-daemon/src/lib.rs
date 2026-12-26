mod bot_session;
pub mod debug_api;
pub mod engine;
pub mod harness;
pub mod pty_backend;
pub mod remote;
pub mod server;
pub mod service;

pub use debug_api::DebugApiConfig;
pub use engine::{BotTerminalView, DaemonCore, DaemonDeps, DaemonOptions, EventRecord};
pub use harness::DaemonHarness;
pub use pty_backend::{NativePtyBackend, PtyBackend, PtySession, ScriptedPtyBackend};
pub use server::{run_daemon, run_daemon_with_deps, run_daemon_with_options, run_server_loop};
pub use service::{AntiSleepController, ServiceDescriptor, install_service, render_service_unit, uninstall_service};
