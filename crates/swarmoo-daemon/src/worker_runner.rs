use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use swarmoo_cli_adapter::{WorkerLaunchPlan, WorkerStreamEvent, parse_stream_json_line};
use swarmoo_core::{EngineKind, IpcEvent};
use swarmoo_vt::Terminal;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub type WorkerFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerExitStatus {
    pub exit_code: Option<i32>,
    pub cancelled: bool,
}

pub trait WorkerHandle: Send {
    fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>>;
    fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>>;
    fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>>;
}

pub trait WorkerBackend: Send + Sync {
    fn spawn(
        &self,
        run_id: &str,
        engine: EngineKind,
        plan: WorkerLaunchPlan,
    ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>>;
}

#[cfg(unix)]
unsafe extern "C" {
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
const POSIX_SIGTERM: i32 = 15;
#[cfg(unix)]
const POSIX_SIGKILL: i32 = 9;

/// Places the child in its own Unix process group so timeout/cancel kills descendants cleanly.
pub(crate) fn configure_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if setpgid(0, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Cross-platform child process-group/Job Object guard so cancel and timeout reap descendants.
pub(crate) struct ProcessGroupGuard {
    #[cfg(windows)]
    job: Option<isize>,
}

impl ProcessGroupGuard {
    pub(crate) fn attach(child: &Child) -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };
            use windows::core::PCWSTR;

            let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok();
            if let Some(job_handle) = job {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok_cfg = unsafe {
                    SetInformationJobObject(
                        job_handle,
                        JobObjectExtendedLimitInformation,
                        (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    )
                }
                .is_ok();
                if ok_cfg
                    && let Some(raw_proc) = child.raw_handle()
                    && unsafe { AssignProcessToJobObject(job_handle, HANDLE(raw_proc)) }.is_ok()
                {
                    return Self {
                        job: Some(job_handle.0 as isize),
                    };
                }
                unsafe {
                    let _ = CloseHandle(job_handle);
                }
            }
            Self { job: None }
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Self {}
        }
    }

    #[cfg(windows)]
    pub(crate) fn terminate(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::TerminateJobObject;
        if let Some(raw) = self.job.take() {
            let h = HANDLE(raw as *mut std::ffi::c_void);
            unsafe {
                let _ = TerminateJobObject(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Sends `SIGTERM` to the child process group (or terminates the Windows Job Object), waits up to
/// `grace`, then escalates to `SIGKILL`.
pub(crate) async fn kill_process_group(
    pgid: Option<u32>,
    job_guard: &mut ProcessGroupGuard,
    child: &mut Child,
    grace: Duration,
) -> Option<i32> {
    #[cfg(unix)]
    {
        let _ = job_guard;
        if let Some(id) = pgid {
            let pgrp = -(id as i32);
            // Signal the entire group created by `setpgid(0, 0)`.
            unsafe {
                let _ = kill(pgrp, POSIX_SIGTERM);
            }
            let deadline = tokio::time::Instant::now() + grace;
            let mut leader_exited = false;
            let mut exited_code = None;
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(status)) = child.try_wait() {
                    leader_exited = true;
                    exited_code = status.code();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            // Escalate if leader or any grandchild in the process group is still alive.
            if unsafe { kill(pgrp, 0) } == 0 {
                unsafe {
                    let _ = kill(pgrp, POSIX_SIGKILL);
                }
            }
            if leader_exited {
                return exited_code;
            }
        }
        let _ = child.kill().await;
        match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => None,
        }
    }
    #[cfg(windows)]
    {
        let _ = (pgid, grace);
        job_guard.terminate();
        let _ = child.kill().await;
        match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => None,
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = (pgid, job_guard, grace);
        let _ = child.kill().await;
        match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
            Ok(Ok(status)) => status.code(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NativeWorkerBackend {
    worker_logs_dir: PathBuf,
}

impl NativeWorkerBackend {
    pub fn new(worker_logs_dir: impl Into<PathBuf>) -> Self {
        Self {
            worker_logs_dir: worker_logs_dir.into(),
        }
    }
}

enum StreamLine {
    Stdout(String),
    Stderr(String),
}

struct NativeWorkerHandle {
    engine: EngineKind,
    pgid: Option<u32>,
    job_guard: ProcessGroupGuard,
    child: Child,
    rx: mpsc::Receiver<StreamLine>,
    pending: VecDeque<WorkerStreamEvent>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    log_file: Arc<Mutex<Option<File>>>,
    cancelled: bool,
    exit_status: Option<WorkerExitStatus>,
}

impl WorkerHandle for NativeWorkerHandle {
    fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
        Box::pin(async move {
            loop {
                if let Some(ev) = self.pending.pop_front() {
                    return Some(ev);
                }
                let item = self.rx.recv().await?;
                match item {
                    StreamLine::Stdout(line) => {
                        append_log_line(&self.log_file, &line);
                        let events = parse_stream_json_line(self.engine, &line);
                        if events.is_empty() {
                            return Some(WorkerStreamEvent::RawLine { line });
                        }
                        self.pending.extend(events);
                    }
                    StreamLine::Stderr(line) => {
                        let wrapped = serde_json::json!({ "swarmoo_stderr": line }).to_string();
                        append_log_line(&self.log_file, &wrapped);
                        return Some(WorkerStreamEvent::RawLine {
                            line: format!("[stderr] {line}"),
                        });
                    }
                }
            }
        })
    }

    fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
        Box::pin(async move {
            if self.exit_status.is_some() {
                return Ok(());
            }
            self.cancelled = true;
            let code = kill_process_group(
                self.pgid,
                &mut self.job_guard,
                &mut self.child,
                Duration::from_millis(500),
            )
            .await;
            if let Some(t) = self.stdout_task.take() {
                t.abort();
            }
            if let Some(t) = self.stderr_task.take() {
                t.abort();
            }
            self.exit_status = Some(WorkerExitStatus {
                exit_code: code,
                cancelled: true,
            });
            Ok(())
        })
    }

    fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
        Box::pin(async move {
            if let Some(status) = self.exit_status {
                return Ok(status);
            }
            if let Some(t) = self.stdout_task.take() {
                let _ = t.await;
            }
            if let Some(t) = self.stderr_task.take() {
                let _ = t.await;
            }
            let status = self.child.wait().await?;
            let result = WorkerExitStatus {
                exit_code: status.code(),
                cancelled: self.cancelled,
            };
            self.exit_status = Some(result);
            Ok(result)
        })
    }
}

fn append_log_line(log_file: &Arc<Mutex<Option<File>>>, line: &str) {
    if let Some(file) = log_file.lock().as_mut() {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

impl WorkerBackend for NativeWorkerBackend {
    fn spawn(
        &self,
        run_id: &str,
        engine: EngineKind,
        plan: WorkerLaunchPlan,
    ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
        let logs_dir = self.worker_logs_dir.clone();
        let run_id_owned = run_id.to_string();
        Box::pin(async move {
            fs::create_dir_all(&logs_dir)?;
            let log_path = logs_dir.join(format!("{run_id_owned}.jsonl"));
            let log_file = File::create(&log_path)?;

            let mut cmd = Command::new(&plan.program);
            cmd.args(&plan.args)
                .current_dir(&plan.cwd)
                .envs(plan.env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            configure_process_group(&mut cmd);

            let mut child = cmd.spawn()?;
            let pgid = child.id();
            let job_guard = ProcessGroupGuard::attach(&child);
            let stdout = child.stdout.take().ok_or_else(|| {
                io::Error::new(io::ErrorKind::BrokenPipe, "missing worker stdout pipe")
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                io::Error::new(io::ErrorKind::BrokenPipe, "missing worker stderr pipe")
            })?;

            let (tx, rx) = mpsc::channel(256);
            let tx_out = tx.clone();
            let stdout_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx_out.send(StreamLine::Stdout(line)).await.is_err() {
                        break;
                    }
                }
            });
            let stderr_task = tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(StreamLine::Stderr(line)).await.is_err() {
                        break;
                    }
                }
            });

            Ok(Box::new(NativeWorkerHandle {
                engine,
                pgid,
                job_guard,
                child,
                rx,
                pending: VecDeque::new(),
                stdout_task: Some(stdout_task),
                stderr_task: Some(stderr_task),
                log_file: Arc::new(Mutex::new(Some(log_file))),
                cancelled: false,
                exit_status: None,
            }) as Box<dyn WorkerHandle>)
        })
    }
}

#[derive(Debug, Clone)]
pub struct ScriptedWorkerRun {
    pub events: Vec<WorkerStreamEvent>,
    pub exit_status: WorkerExitStatus,
}

#[derive(Debug, Clone)]
pub struct SpawnedWorkerCall {
    pub run_id: String,
    pub engine: EngineKind,
    pub plan: WorkerLaunchPlan,
    pub cancelled: bool,
}

#[derive(Clone, Default)]
pub struct ScriptedWorkerBackend {
    inner: Arc<Mutex<ScriptedWorkerState>>,
}

#[derive(Default)]
struct ScriptedWorkerState {
    by_run_id: BTreeMap<String, ScriptedWorkerRun>,
    queue: VecDeque<Result<ScriptedWorkerRun, String>>,
    spawned: Vec<(SpawnedWorkerCall, Arc<AtomicBool>)>,
}

impl ScriptedWorkerBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn script_run(&self, run_id: impl Into<String>, run: ScriptedWorkerRun) {
        self.inner.lock().by_run_id.insert(run_id.into(), run);
    }

    pub fn enqueue_run(&self, run: ScriptedWorkerRun) {
        self.inner.lock().queue.push_back(Ok(run));
    }

    pub fn enqueue_spawn_error(&self, message: impl Into<String>) {
        self.inner.lock().queue.push_back(Err(message.into()));
    }

    pub fn spawned_calls(&self) -> Vec<SpawnedWorkerCall> {
        self.inner
            .lock()
            .spawned
            .iter()
            .map(|(call, flag)| {
                let mut copy = call.clone();
                copy.cancelled = flag.load(Ordering::Acquire);
                copy
            })
            .collect()
    }
}

struct ScriptedWorkerHandle {
    events: VecDeque<WorkerStreamEvent>,
    exit_status: WorkerExitStatus,
    cancelled: Arc<AtomicBool>,
}

impl WorkerHandle for ScriptedWorkerHandle {
    fn next_event(&mut self) -> WorkerFuture<'_, Option<WorkerStreamEvent>> {
        let ev = if self.cancelled.load(Ordering::Acquire) {
            None
        } else {
            self.events.pop_front()
        };
        Box::pin(async move { ev })
    }

    fn cancel(&mut self) -> WorkerFuture<'_, io::Result<()>> {
        self.cancelled.store(true, Ordering::Release);
        self.exit_status.cancelled = true;
        Box::pin(async { Ok(()) })
    }

    fn exit_status(&mut self) -> WorkerFuture<'_, io::Result<WorkerExitStatus>> {
        let status = self.exit_status;
        Box::pin(async move { Ok(status) })
    }
}

impl WorkerBackend for ScriptedWorkerBackend {
    fn spawn(
        &self,
        run_id: &str,
        engine: EngineKind,
        plan: WorkerLaunchPlan,
    ) -> WorkerFuture<'_, io::Result<Box<dyn WorkerHandle>>> {
        let mut state = self.inner.lock();
        let next = state
            .by_run_id
            .remove(run_id)
            .map(Ok)
            .or_else(|| state.queue.pop_front())
            .unwrap_or_else(|| {
                Ok(ScriptedWorkerRun {
                    events: Vec::new(),
                    exit_status: WorkerExitStatus {
                        exit_code: Some(0),
                        cancelled: false,
                    },
                })
            });
        let script = match next {
            Ok(s) => s,
            Err(msg) => return Box::pin(async move { Err(io::Error::other(msg)) }),
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        state.spawned.push((
            SpawnedWorkerCall {
                run_id: run_id.to_string(),
                engine,
                plan,
                cancelled: false,
            },
            Arc::clone(&cancelled),
        ));
        Box::pin(async move {
            Ok(Box::new(ScriptedWorkerHandle {
                events: script.events.into(),
                exit_status: script.exit_status,
                cancelled,
            }) as Box<dyn WorkerHandle>)
        })
    }
}

/// Projects normalized headless `WorkerStreamEvent`s into a read-only `swarmoo_vt::Terminal`
/// and produces `IpcEvent::WorkerOutput` / `IpcEvent::WorkerSnapshot` payloads.
pub struct WorkerLogProjector {
    run_id: String,
    task_id: String,
    terminal: Terminal,
    seq: u64,
}

impl WorkerLogProjector {
    pub fn new(
        run_id: impl Into<String>,
        task_id: impl Into<String>,
        cols: u16,
        rows: u16,
        max_scrollback: usize,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            task_id: task_id.into(),
            terminal: Terminal::new(cols, rows, max_scrollback),
            seq: 0,
        }
    }

    pub fn project_event(&mut self, event: &WorkerStreamEvent) -> IpcEvent {
        let formatted = format_event_ansi(event);
        let bytes = formatted.into_bytes();
        self.terminal.feed(&bytes);
        self.seq += 1;
        IpcEvent::WorkerOutput {
            run_id: self.run_id.clone(),
            task_id: self.task_id.clone(),
            seq: self.seq,
            data: bytes,
        }
    }

    pub fn snapshot_event(&self) -> IpcEvent {
        IpcEvent::WorkerSnapshot {
            run_id: self.run_id.clone(),
            task_id: self.task_id.clone(),
            cols: self.terminal.cols(),
            rows: self.terminal.rows(),
            vt_replay: self.terminal.format_vt_replay(),
        }
    }

    pub fn plain_screen(&self) -> String {
        self.terminal.format_plain_active_screen()
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
}

fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn format_event_ansi(event: &WorkerStreamEvent) -> String {
    match event {
        WorkerStreamEvent::SessionStarted { cli_session_id } => {
            format!("\x1b[2;36m[session] {cli_session_id}\x1b[0m\r\n")
        }
        WorkerStreamEvent::TextDelta { text } => {
            let mut body = crlf(text);
            if !body.ends_with('\n') {
                body.push_str("\r\n");
            }
            body
        }
        WorkerStreamEvent::ToolCall { tool, summary } => {
            format!("\x1b[33m→ {tool}: {}\x1b[0m\r\n", crlf(summary))
        }
        WorkerStreamEvent::ToolResult {
            tool,
            is_error,
            summary,
        } => {
            if *is_error {
                format!("\x1b[31m✗ {tool}: {}\x1b[0m\r\n", crlf(summary))
            } else {
                format!("\x1b[32m✓ {tool}: {}\x1b[0m\r\n", crlf(summary))
            }
        }
        WorkerStreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
        } => {
            format!("\x1b[2m[tokens] in={input_tokens} out={output_tokens}\x1b[0m\r\n")
        }
        WorkerStreamEvent::RateLimited {
            resets_at_epoch_secs,
            detail,
        } => match resets_at_epoch_secs {
            Some(ts) => format!(
                "\x1b[1;33m[rate-limit] {} (resets_at={ts})\x1b[0m\r\n",
                crlf(detail)
            ),
            None => format!("\x1b[1;33m[rate-limit] {}\x1b[0m\r\n", crlf(detail)),
        },
        WorkerStreamEvent::TurnCompleted { is_error, summary } => {
            if *is_error {
                format!("\x1b[1;31m[error] {}\x1b[0m\r\n", crlf(summary))
            } else {
                format!("\x1b[1;32m[done] {}\x1b[0m\r\n", crlf(summary))
            }
        }
        WorkerStreamEvent::RawLine { line } => {
            format!("\x1b[2m{}\x1b[0m\r\n", crlf(line))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tempfile::tempdir;

    #[test]
    fn worker_log_projector_renders_ansi_and_vt_replay_snapshot() {
        let mut proj = WorkerLogProjector::new("run-1", "task-1", 100, 24, 1000);
        let ev1 = proj.project_event(&WorkerStreamEvent::SessionStarted {
            cli_session_id: "sid-abc".into(),
        });
        assert!(matches!(ev1, IpcEvent::WorkerOutput { seq: 1, .. }));

        let _ = proj.project_event(&WorkerStreamEvent::ToolCall {
            tool: "Read".into(),
            summary: "src/lib.rs".into(),
        });
        let _ = proj.project_event(&WorkerStreamEvent::TurnCompleted {
            is_error: false,
            summary: "all checks green".into(),
        });

        assert_eq!(proj.seq(), 3);
        let screen = proj.plain_screen();
        assert!(screen.contains("[session] sid-abc"));
        assert!(screen.contains("Read: src/lib.rs"));
        assert!(screen.contains("[done] all checks green"));

        let snap = proj.snapshot_event();
        let IpcEvent::WorkerSnapshot {
            run_id,
            task_id,
            cols,
            rows,
            vt_replay,
        } = snap
        else {
            panic!("expected WorkerSnapshot");
        };
        assert_eq!(run_id, "run-1");
        assert_eq!(task_id, "task-1");
        assert_eq!((cols, rows), (100, 24));
        assert!(!vt_replay.is_empty());
    }

    #[tokio::test]
    async fn scripted_worker_backend_streams_events_and_records_cancellation() {
        let backend = ScriptedWorkerBackend::new();
        backend.script_run(
            "run-42",
            ScriptedWorkerRun {
                events: vec![
                    WorkerStreamEvent::SessionStarted {
                        cli_session_id: "sess-1".into(),
                    },
                    WorkerStreamEvent::TextDelta {
                        text: "hello".into(),
                    },
                ],
                exit_status: WorkerExitStatus {
                    exit_code: Some(0),
                    cancelled: false,
                },
            },
        );
        let plan = WorkerLaunchPlan {
            program: "claude".into(),
            args: vec!["--resume".into(), "prev".into()],
            env: vec![],
            cwd: PathBuf::from("/tmp"),
            profile_dir: PathBuf::from("/tmp/profile"),
            mcp_config_path: None,
        };
        let mut handle = backend.spawn("run-42", EngineKind::ClaudeCode, plan).await.unwrap();
        assert_eq!(
            handle.next_event().await,
            Some(WorkerStreamEvent::SessionStarted {
                cli_session_id: "sess-1".into(),
            })
        );
        handle.cancel().await.unwrap();
        assert_eq!(handle.next_event().await, None);
        assert!(handle.exit_status().await.unwrap().cancelled);
        assert!(backend.spawned_calls()[0].cancelled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_worker_backend_cancel_kills_grandchild_within_two_seconds() {
        let dir = tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let logs_dir = dir.path().join("logs");
        let backend = NativeWorkerBackend::new(&logs_dir);

        let script = format!("sleep 30 & echo $! > '{}' && wait", pid_file.display());
        let plan = WorkerLaunchPlan {
            program: "sh".into(),
            args: vec!["-c".into(), script],
            env: vec![],
            cwd: dir.path().to_path_buf(),
            profile_dir: dir.path().to_path_buf(),
            mcp_config_path: None,
        };

        let mut handle = backend
            .spawn("run-killpg", EngineKind::ClaudeCode, plan)
            .await
            .unwrap();

        let mut grandchild_pid: Option<i32> = None;
        for _ in 0..50 {
            if let Ok(raw) = fs::read_to_string(&pid_file)
                && let Ok(parsed) = raw.trim().parse::<i32>()
            {
                grandchild_pid = Some(parsed);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let gpid = grandchild_pid.expect("grandchild pid file should be written");
        assert_eq!(unsafe { kill(gpid, 0) }, 0, "grandchild should be alive before cancel");

        let started = Instant::now();
        handle.cancel().await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(handle.exit_status().await.unwrap().cancelled);

        let mut dead = false;
        for _ in 0..20 {
            if unsafe { kill(gpid, 0) } != 0 {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(dead, "grandchild pid {gpid} must be terminated after cancel");
        assert!(logs_dir.join("run-killpg.jsonl").exists());
    }
}
