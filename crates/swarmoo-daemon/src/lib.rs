pub mod bot_hub;
mod bot_session;
pub mod collab;
pub mod core;
pub mod debug_api;
pub mod harness;
pub mod lease;
pub mod orchestrator;
pub mod pty_backend;
pub mod ratchet;
pub mod remote;
pub mod scheduler;
pub mod server;
pub mod service;
pub mod worker_runner;

pub use core::{BotTerminalView, DaemonCore, DaemonDeps, DaemonOptions, EventRecord};
pub use debug_api::DebugApiConfig;
pub use harness::DaemonHarness;
pub use lease::{LeaseConflict, ScopeLeaseTable};
pub use pty_backend::{NativePtyBackend, PtyBackend, PtySession, ScriptedPtyBackend};
pub use ratchet::{
    FileSnapshot, NativeRatchetRunner, RatchetAuditOutcome, RatchetExecReq, RatchetExecutor,
    RatchetRunner, ScriptedRatchetRunner,
};
pub use scheduler::{CliInventoryProbe, EngineRouter, OsCliProbe, Scheduler, StaticCliProbe};
pub use server::{run_daemon, run_daemon_with_deps, run_daemon_with_options, run_server_loop};
pub use service::{
    AntiSleepController, ServiceDescriptor, install_service, render_service_unit, uninstall_service,
};
pub use worker_runner::{
    NativeWorkerBackend, ScriptedWorkerBackend, ScriptedWorkerRun, WorkerBackend,
    WorkerExitStatus, WorkerHandle, WorkerLogProjector,
};
