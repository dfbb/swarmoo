use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaRoots {
    pub codex_homes: Vec<PathBuf>,
    pub claude_config_dirs: Vec<PathBuf>,
    pub agy_bin: Option<PathBuf>,
}

/// Canonical system-boundary port for quota probing, hooks, and clocks.
/// Reused directly by `swarmoo-daemon::DaemonDeps`.
pub trait ProbeEnv: Send + Sync {
    fn now_utc(&self) -> DateTime<Utc>;
    fn run_probe_cmd(
        &self,
        program: &str,
        args: &[&str],
        env: &[(String, String)],
    ) -> io::Result<(i32, Vec<u8>)>;
    fn quota_roots(&self) -> QuotaRoots;
}

/// Production adapter backed by the OS clock, local subprocesses, and default CLI dirs.
#[derive(Debug, Default, Clone)]
pub struct OsProbeEnv;

impl ProbeEnv for OsProbeEnv {
    fn now_utc(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn run_probe_cmd(
        &self,
        program: &str,
        args: &[&str],
        env: &[(String, String)],
    ) -> io::Result<(i32, Vec<u8>)> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output()?;
        let code = out.status.code().unwrap_or(-1);
        Ok((code, out.stdout))
    }

    fn quota_roots(&self) -> QuotaRoots {
        let home = dirs::home_dir();
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".claude")));
        QuotaRoots {
            codex_homes: codex_home.into_iter().collect(),
            claude_config_dirs: claude_dir.into_iter().collect(),
            agy_bin: Some(PathBuf::from("agy")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

type StubKey = (String, Vec<String>);
type StubReply = Result<(i32, Vec<u8>), io::ErrorKind>;

/// Deterministic test adapter with controllable clock, fixture roots, and stubbed or
/// real command execution.
#[derive(Debug, Clone)]
pub struct FixtureProbeEnv {
    now: Arc<Mutex<DateTime<Utc>>>,
    roots: QuotaRoots,
    exact_stubs: Arc<Mutex<BTreeMap<StubKey, StubReply>>>,
    program_stubs: Arc<Mutex<BTreeMap<String, StubReply>>>,
    recorded: Arc<Mutex<Vec<RecordedCommand>>>,
    passthrough_commands: bool,
}

impl FixtureProbeEnv {
    pub fn new(now: DateTime<Utc>, roots: QuotaRoots) -> Self {
        Self {
            now: Arc::new(Mutex::new(now)),
            roots,
            exact_stubs: Arc::new(Mutex::new(BTreeMap::new())),
            program_stubs: Arc::new(Mutex::new(BTreeMap::new())),
            recorded: Arc::new(Mutex::new(Vec::new())),
            passthrough_commands: false,
        }
    }

    pub fn with_passthrough_commands(mut self, enabled: bool) -> Self {
        self.passthrough_commands = enabled;
        self
    }

    pub fn set_now(&self, now: DateTime<Utc>) {
        *self.now.lock() = now;
    }

    pub fn advance(&self, delta: Duration) {
        let mut guard = self.now.lock();
        *guard += delta;
    }

    pub fn stub_cmd(&self, program: &str, args: &[&str], exit_code: i32, stdout: Vec<u8>) {
        let key = (
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
        );
        self.exact_stubs.lock().insert(key, Ok((exit_code, stdout)));
    }

    pub fn stub_program(&self, program: &str, exit_code: i32, stdout: Vec<u8>) {
        self.program_stubs
            .lock()
            .insert(program.to_string(), Ok((exit_code, stdout)));
    }

    pub fn stub_cmd_error(&self, program: &str, args: &[&str], kind: io::ErrorKind) {
        let key = (
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
        );
        self.exact_stubs.lock().insert(key, Err(kind));
    }

    pub fn recorded_commands(&self) -> Vec<RecordedCommand> {
        self.recorded.lock().clone()
    }
}

impl ProbeEnv for FixtureProbeEnv {
    fn now_utc(&self) -> DateTime<Utc> {
        *self.now.lock()
    }

    fn run_probe_cmd(
        &self,
        program: &str,
        args: &[&str],
        env: &[(String, String)],
    ) -> io::Result<(i32, Vec<u8>)> {
        self.recorded.lock().push(RecordedCommand {
            program: program.to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            env: env.to_vec(),
        });

        let key = (
            program.to_string(),
            args.iter().map(|s| (*s).to_string()).collect(),
        );
        if let Some(reply) = self.exact_stubs.lock().get(&key).cloned() {
            return reply.map_err(|kind| io::Error::new(kind, "fixture command error"));
        }
        if let Some(reply) = self.program_stubs.lock().get(program).cloned() {
            return reply.map_err(|kind| io::Error::new(kind, "fixture command error"));
        }
        if self.passthrough_commands {
            let mut cmd = Command::new(program);
            cmd.args(args);
            for (k, v) in env {
                cmd.env(k, v);
            }
            let out = cmd.output()?;
            return Ok((out.status.code().unwrap_or(-1), out.stdout));
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("unstubbed fixture command: {program}"),
        ))
    }

    fn quota_roots(&self) -> QuotaRoots {
        self.roots.clone()
    }
}
