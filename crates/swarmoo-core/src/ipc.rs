use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot};

use crate::config::{Config, ConfigPatch};
use crate::domain::{
    AssetLayer, BlackboardEntry, BlackboardTask, Bot, BotRole, BotSpawnSpec, BotState,
    CapabilityAsset, CapabilityBinding, CapabilityKind, CapabilityPreviewResult,
    CapabilitySummary, CapabilityVersionRecord, ChatMessage, FindingAdjudication,
    ImportedSkillReport, InboxItem, InboxNew, InboxStatus, PowEvidence, Project, ProjectSpec,
    QuotaSnapshot, RatchetResult, RemoteStatus, ResolvedSkillEntry, ReviewFinding, RiskLane,
    ScopeLeaseRecord, SearchHit, TaskSpec, TaskStatus, VersionPin, WorkerRunRecord,
    WorkerRunStatus, WorkspaceSnapshot,
};
use crate::orchestration::{
    AuditLayer, AuditVerdict, BudgetTopUp, GenerationHandoff, MilestoneRecord,
    OrchestrationRunDetail, OrchestrationRunStatus, OrchestrationRunSummary,
    OrchestrationStartSpec, OrchestrationStrategyInput, PlanProposal, ProposedRatchet,
    SwarmBusKind, SwarmBusMessage,
};
use crate::paths::SwarmooPaths;

pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_SPAWN_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    DaemonStop,
    SubscribeEvents,
    GetSnapshot,
    ConfigGet,
    ConfigUpdate(ConfigPatch),
    ProjectList,
    ProjectUpsert(ProjectSpec),
    ProjectBatchUpsert(Vec<ProjectSpec>),
    ProjectDelete {
        project_id: String,
    },
    BotList {
        project_id: Option<String>,
    },
    BotSpawn(BotSpawnSpec),
    BotRestart {
        bot_id: String,
    },
    BotTeardown {
        bot_id: String,
    },
    BotDelete {
        bot_id: String,
    },
    BotHookReport {
        bot_id: String,
        state_hint: BotState,
    },
    PtyAttach {
        bot_id: String,
        cols: u16,
        rows: u16,
    },
    PtyInput {
        bot_id: String,
        bytes: Vec<u8>,
    },
    PtyResize {
        bot_id: String,
        cols: u16,
        rows: u16,
    },
    ChatPost {
        project_id: String,
        channel_id: String,
        sender_id: String,
        content: String,
    },
    ChatList {
        project_id: String,
        channel_id: String,
        limit: usize,
    },
    InboxSend(InboxNew),
    InboxList {
        scope: String,
        project_id: Option<String>,
        bot_id: Option<String>,
        status: Option<InboxStatus>,
        limit: Option<usize>,
    },
    InboxResolve {
        item_id: String,
        approved: bool,
        note: Option<String>,
    },
    InboxReopen {
        item_id: String,
    },
    BbGet {
        namespace: String,
        key: String,
    },
    BbList {
        namespace: String,
    },
    BbCasSet {
        namespace: String,
        key: String,
        expected_version: u64,
        value_json: String,
        updated_by: String,
    },
    BbSearch {
        project_id: String,
        query: String,
        tier: Option<String>,
        limit: usize,
    },
    TaskList {
        project_id: Option<String>,
        status: Option<TaskStatus>,
        lane: Option<RiskLane>,
        task_id: Option<String>,
        limit: Option<usize>,
    },
    TaskUpsert(TaskSpec),
    TaskCancel {
        task_id: String,
    },
    TaskDelete {
        task_id: String,
    },
    TaskSubmitPow {
        task_id: String,
        pow: PowEvidence,
    },
    TaskReviewSubmit {
        task_id: String,
        reviewer_id: Option<String>,
        winner_candidate: Option<String>,
        summary: String,
        findings: Vec<ReviewFinding>,
    },
    TaskAdjudicateFinding {
        task_id: String,
        round: u32,
        finding_index: usize,
        adjudication: FindingAdjudication,
        note: Option<String>,
    },
    TaskRunRatchets {
        task_id: String,
    },
    WorkerRunList {
        project_id: Option<String>,
        task_id: Option<String>,
        #[serde(default)]
        orchestration_run_id: Option<String>,
        status: Option<WorkerRunStatus>,
        limit: Option<usize>,
    },
    WorkerRunGet {
        run_id: String,
    },
    WorkerRunCancel {
        run_id: String,
    },
    WorkerTerminalAttach {
        run_id: String,
        cols: u16,
        rows: u16,
    },
    ScopeLeaseList {
        project_id: Option<String>,
    },
    ShimCheck {
        bot_id: String,
        program: String,
        args: Vec<String>,
        cwd: PathBuf,
    },
    QuotaProbeNow,
    SleepytokenTick {
        project_id: String,
    },
    CapabilityList {
        kind: Option<CapabilityKind>,
        project_id: Option<String>,
        query: Option<String>,
    },
    CapabilityGet {
        kind: CapabilityKind,
        id: String,
        project_id: Option<String>,
        version: VersionPin,
    },
    CapabilitySave {
        kind: CapabilityKind,
        id: String,
        layer: AssetLayer,
        project_id: Option<String>,
        content: String,
        note: Option<String>,
    },
    CapabilityDeleteOverride {
        kind: CapabilityKind,
        id: String,
        layer: AssetLayer,
        project_id: Option<String>,
    },
    CapabilityVersions {
        kind: CapabilityKind,
        id: String,
        layer: AssetLayer,
        project_id: Option<String>,
    },
    CapabilityRollback {
        kind: CapabilityKind,
        id: String,
        layer: AssetLayer,
        project_id: Option<String>,
        target_version: u32,
    },
    SkillImportDir {
        src_dir: PathBuf,
        layer: AssetLayer,
        project_id: Option<String>,
    },
    SkillSetScriptTrust {
        skill_id: String,
        layer: AssetLayer,
        project_id: Option<String>,
        trusted: bool,
    },
    SkillListForContext {
        project_id: Option<String>,
        bot_id: Option<String>,
        run_id: Option<String>,
        bundle_hash: Option<String>,
    },
    SkillRead {
        skill_id: String,
        subpath: Option<String>,
        project_id: Option<String>,
        caller_id: Option<String>,
        bundle_hash: Option<String>,
    },
    CapabilityBindingUpsert(CapabilityBinding),
    CapabilityBindingDelete {
        binding_id: String,
    },
    CapabilityBindingList {
        project_id: Option<String>,
    },
    CapabilityPreview {
        project_id: String,
        role: BotRole,
        bot_id: Option<String>,
        task_spec: Option<Box<TaskSpec>>,
    },
    TemplateExport {
        project_id: String,
        dest: PathBuf,
    },
    TemplateImport {
        src: PathBuf,
        repo_path: PathBuf,
    },
    RemoteToggle {
        enabled: bool,
        password: Option<String>,
    },
    OrchestrationStart(OrchestrationStartSpec),
    OrchestrationList {
        project_id: Option<String>,
        strategy: Option<OrchestrationStrategyInput>,
        status: Option<OrchestrationRunStatus>,
        limit: Option<usize>,
    },
    OrchestrationGet {
        run_id: String,
    },
    OrchestrationPause {
        run_id: String,
        reason: Option<String>,
    },
    OrchestrationResume {
        run_id: String,
        steering_note: Option<String>,
        #[serde(default)]
        add_constraints: Vec<String>,
        budget_top_up: Option<BudgetTopUp>,
        retry_milestone_id: Option<String>,
    },
    OrchestrationCancel {
        run_id: String,
    },
    OrchestrationRotate {
        run_id: String,
        reason: Option<String>,
    },
    OrchestrationProposePlan {
        run_id: String,
        proposal: PlanProposal,
    },
    OrchestrationApprovePlan {
        run_id: String,
        approved: bool,
        note: Option<String>,
    },
    OrchestrationApproveRatchet {
        run_id: String,
        proposed_ratchet_id: String,
        approved: bool,
        note: Option<String>,
    },
    OrchestrationAuditSubmit {
        run_id: String,
        milestone_scope: String,
        layer: AuditLayer,
        approved: bool,
        summary: String,
        #[serde(default)]
        findings: Vec<ReviewFinding>,
        winner_candidate: Option<String>,
    },
    OrchestrationAdjudicateFinding {
        run_id: String,
        milestone_scope: String,
        audit_attempt: u32,
        layer: AuditLayer,
        finding_index: usize,
        adjudication: FindingAdjudication,
        note: Option<String>,
    },
    OrchestrationHandoffGet {
        run_id: String,
        generation: Option<u32>,
        handoff_id: Option<String>,
    },
    SwarmBusPost {
        run_id: String,
        channel: Option<String>,
        kind: SwarmBusKind,
        content: String,
        #[serde(default)]
        mentions: Vec<String>,
        reply_to_seq: Option<u64>,
        requires_ack: Option<bool>,
    },
    SwarmBusRead {
        run_id: String,
        channel: Option<String>,
        since_seq: Option<u64>,
        limit: Option<usize>,
        mention_target: Option<String>,
    },
    SwarmBusAck {
        run_id: String,
        seq: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SleepytokenTickResult {
    pub ran: bool,
    pub reason: Option<String>,
    pub bot_id: Option<String>,
    pub branch: Option<String>,
    pub candidate_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcResponse {
    Ack {
        message: String,
    },
    Snapshot(WorkspaceSnapshot),
    Config(Config),
    Projects(Vec<Project>),
    Project(Project),
    Bots(Vec<Bot>),
    Bot(Bot),
    ChatMessage(ChatMessage),
    ChatMessages(Vec<ChatMessage>),
    InboxItem(InboxItem),
    InboxItems(Vec<InboxItem>),
    BlackboardEntry(Option<BlackboardEntry>),
    BlackboardEntries(Vec<BlackboardEntry>),
    SearchHits(Vec<SearchHit>),
    Tasks(Vec<BlackboardTask>),
    Task(BlackboardTask),
    RatchetResults(Vec<RatchetResult>),
    WorkerRuns(Vec<WorkerRunRecord>),
    WorkerRun(WorkerRunRecord),
    ScopeLeases(Vec<ScopeLeaseRecord>),
    Quota(QuotaSnapshot),
    Sleepytoken(SleepytokenTickResult),
    Capabilities(Vec<CapabilitySummary>),
    Capability(CapabilityAsset),
    CapabilityVersions(Vec<CapabilityVersionRecord>),
    SkillImported(ImportedSkillReport),
    SkillsForContext(Vec<ResolvedSkillEntry>),
    SkillFile {
        skill_id: String,
        subpath: String,
        content: String,
    },
    CapabilityBindings(Vec<CapabilityBinding>),
    CapabilityBinding(CapabilityBinding),
    CapabilityPreview(CapabilityPreviewResult),
    PathResult {
        path: PathBuf,
    },
    BackupResult {
        backup: String,
    },
    RemoteStatus(RemoteStatus),
    OrchestrationRun(OrchestrationRunDetail),
    OrchestrationRuns(Vec<OrchestrationRunSummary>),
    GenerationHandoff(Option<GenerationHandoff>),
    AuditVerdict(AuditVerdict),
    ProposedRatchet(ProposedRatchet),
    SwarmBusMessage(SwarmBusMessage),
    SwarmBusMessages(Vec<SwarmBusMessage>),
    CasConflict {
        current_version: u64,
        current_value_json: String,
    },
    ShimVerdict {
        allow: bool,
        extra_args: Vec<String>,
        reason: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

impl IpcResponse {
    pub fn ack(message: impl Into<String>) -> Self {
        Self::Ack {
            message: message.into(),
        }
    }

    pub fn is_ok(&self) -> bool {
        !matches!(
            self,
            Self::Error { .. }
                | Self::CasConflict { .. }
                | Self::ShimVerdict { allow: false, .. }
        )
    }

    /// Converts a successful typed response into its external JSON payload for
    /// CLI stdout and MCP tool results.
    pub fn to_payload_json(&self) -> serde_json::Value {
        match self {
            Self::Ack { message } => serde_json::json!({ "ok": true, "message": message }),
            Self::Snapshot(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Config(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Projects(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Project(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Bots(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Bot(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::ChatMessage(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::ChatMessages(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::InboxItem(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::InboxItems(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::BlackboardEntry(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::BlackboardEntries(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SearchHits(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Tasks(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Task(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::RatchetResults(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::WorkerRuns(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::WorkerRun(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::ScopeLeases(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Quota(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Sleepytoken(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Capabilities(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::Capability(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::CapabilityVersions(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SkillImported(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SkillsForContext(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SkillFile {
                skill_id,
                subpath,
                content,
            } => serde_json::json!({ "skill_id": skill_id, "subpath": subpath, "content": content }),
            Self::CapabilityBindings(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::CapabilityBinding(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::CapabilityPreview(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::PathResult { path } => serde_json::json!({ "path": path }),
            Self::BackupResult { backup } => serde_json::json!({ "backup": backup }),
            Self::RemoteStatus(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::OrchestrationRun(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::OrchestrationRuns(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::GenerationHandoff(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::AuditVerdict(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::ProposedRatchet(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SwarmBusMessage(v) => serde_json::to_value(v).unwrap_or_default(),
            Self::SwarmBusMessages(v) => serde_json::to_value(v).unwrap_or_default(),
            other => serde_json::to_value(other).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcEvent {
    PtySnapshot {
        bot_id: String,
        cols: u16,
        rows: u16,
        vt_replay: Vec<u8>,
    },
    PtyOutput {
        bot_id: String,
        seq: u64,
        data: Vec<u8>,
    },
    BotStateChanged {
        bot_id: String,
        state: BotState,
    },
    InboxUpdated {
        item_id: String,
        scope: String,
    },
    ChatMessageAdded(ChatMessage),
    TaskUpdated(BlackboardTask),
    WorkerRunUpdated(WorkerRunRecord),
    WorkerSnapshot {
        run_id: String,
        task_id: String,
        cols: u16,
        rows: u16,
        vt_replay: Vec<u8>,
    },
    WorkerOutput {
        run_id: String,
        task_id: String,
        seq: u64,
        data: Vec<u8>,
    },
    SchedulerNotice {
        project_id: String,
        task_id: Option<String>,
        code: String,
        message: String,
    },
    OrchestrationUpdated(OrchestrationRunSummary),
    OrchestrationMilestoneUpdated {
        run_id: String,
        milestone: MilestoneRecord,
    },
    OrchestrationGenerationRotated {
        run_id: String,
        generation: u32,
        reason: String,
        handoff_id: String,
    },
    OrchestrationAuditRecorded {
        run_id: String,
        milestone_scope: String,
        layer: AuditLayer,
        attempt: u32,
        approved: bool,
    },
    SwarmBusMessageAdded(SwarmBusMessage),
    WorkspaceChanged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcFrame {
    Request {
        id: u64,
        req: IpcRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker_token: Option<String>,
    },
    Response {
        id: u64,
        resp: IpcResponse,
    },
    Event(IpcEvent),
}

pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload =
        serde_json::to_vec(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ipc frame too large: {} bytes", payload.len()),
        ));
    }
    let len = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len).await?;
    writer.write_all(&payload).await?;
    writer.flush().await
}

pub async fn read_frame<R, T>(reader: &mut R) -> io::Result<Option<T>>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ipc frame exceeds limit: {len} bytes"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let parsed =
        serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(parsed))
}

#[cfg(unix)]
pub struct IpcStream(tokio::net::UnixStream);

#[cfg(windows)]
pub enum IpcStream {
    Client(tokio::net::windows::named_pipe::NamedPipeClient),
    Server(tokio::net::windows::named_pipe::NamedPipeServer),
}

impl AsyncRead for IpcStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
        }
        #[cfg(windows)]
        match self.get_mut() {
            Self::Client(s) => Pin::new(s).poll_read(cx, buf),
            Self::Server(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for IpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
        }
        #[cfg(windows)]
        match self.get_mut() {
            Self::Client(s) => Pin::new(s).poll_write(cx, buf),
            Self::Server(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().0).poll_flush(cx)
        }
        #[cfg(windows)]
        match self.get_mut() {
            Self::Client(s) => Pin::new(s).poll_flush(cx),
            Self::Server(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        #[cfg(unix)]
        {
            Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
        }
        #[cfg(windows)]
        match self.get_mut() {
            Self::Client(s) => Pin::new(s).poll_shutdown(cx),
            Self::Server(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub struct IpcListener {
    path: PathBuf,
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    next_server: tokio::sync::Mutex<tokio::net::windows::named_pipe::NamedPipeServer>,
}

impl IpcListener {
    pub async fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            let inner = tokio::net::UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self {
                path: path.to_path_buf(),
                inner,
            })
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let name = path.to_string_lossy();
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .create(name.as_ref())?;
            Ok(Self {
                path: path.to_path_buf(),
                next_server: tokio::sync::Mutex::new(server),
            })
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn accept(&self) -> io::Result<IpcStream> {
        #[cfg(unix)]
        {
            let (stream, _) = self.inner.accept().await?;
            Ok(IpcStream(stream))
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let mut slot = self.next_server.lock().await;
            slot.connect().await?;
            let replacement = ServerOptions::new().create(self.path.to_string_lossy().as_ref())?;
            let connected = std::mem::replace(&mut *slot, replacement);
            Ok(IpcStream::Server(connected))
        }
    }
}

#[cfg(unix)]
impl Drop for IpcListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub struct IpcClient;

impl IpcClient {
    pub async fn connect(path: &Path) -> io::Result<IpcStream> {
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(path).await?;
            Ok(IpcStream(stream))
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ClientOptions;
            let client = ClientOptions::new().open(path.to_string_lossy().as_ref())?;
            Ok(IpcStream::Client(client))
        }
    }

    pub async fn send_request_with_token(
        stream: &mut IpcStream,
        req: &IpcRequest,
        worker_token: Option<&str>,
    ) -> io::Result<IpcResponse> {
        let frame = IpcFrame::Request {
            id: 1,
            req: req.clone(),
            worker_token: worker_token.filter(|t| !t.is_empty()).map(str::to_string),
        };
        write_frame(stream, &frame).await?;
        loop {
            match read_frame::<_, IpcFrame>(stream).await? {
                Some(IpcFrame::Response { id: 1, resp }) => return Ok(resp),
                Some(IpcFrame::Event(_)) => continue,
                Some(other) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unexpected ipc frame for single request: {other:?}"),
                    ));
                }
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "daemon closed ipc connection",
                    ));
                }
            }
        }
    }

    pub async fn send_request(stream: &mut IpcStream, req: &IpcRequest) -> io::Result<IpcResponse> {
        let token = env_worker_token();
        Self::send_request_with_token(stream, req, token.as_deref()).await
    }

    pub async fn request_with_token(
        path: &Path,
        req: &IpcRequest,
        worker_token: Option<&str>,
    ) -> io::Result<IpcResponse> {
        let mut stream = Self::connect(path).await?;
        Self::send_request_with_token(&mut stream, req, worker_token).await
    }

    pub async fn request(path: &Path, req: &IpcRequest) -> io::Result<IpcResponse> {
        let token = env_worker_token();
        Self::request_with_token(path, req, token.as_deref()).await
    }

    pub async fn connect_or_spawn(paths: &SwarmooPaths) -> io::Result<IpcStream> {
        let sock = paths.ipc_socket();
        let exe = std::env::current_exe()?;
        let home = paths.home().to_string_lossy().into_owned();
        Self::connect_or_spawn_with(
            &sock,
            &exe,
            &["daemon", "run"],
            &[("SWARMOO_HOME", home.as_str())],
            DEFAULT_SPAWN_TIMEOUT,
        )
        .await
    }

    pub async fn connect_or_spawn_with(
        socket_path: &Path,
        program: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        timeout: Duration,
    ) -> io::Result<IpcStream> {
        if let Ok(stream) = Self::connect(socket_path).await {
            return Ok(stream);
        }

        let mut cmd = std::process::Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.spawn()?;

        let deadline = Instant::now() + timeout;
        loop {
            match Self::connect(socket_path).await {
                Ok(stream) => return Ok(stream),
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_) => tokio::time::sleep(CONNECT_RETRY_INTERVAL).await,
            }
        }
    }

    pub async fn request_or_spawn(
        paths: &SwarmooPaths,
        req: &IpcRequest,
    ) -> io::Result<IpcResponse> {
        let mut stream = Self::connect_or_spawn(paths).await?;
        Self::send_request(&mut stream, req).await
    }
}

#[derive(Default)]
struct PendingState {
    closed: bool,
    map: HashMap<u64, oneshot::Sender<IpcResponse>>,
}

/// Persistent multiplexed Local IPC Session carrying id-correlated RPCs and
/// live `IpcEvent` pushes over a single `IpcStream`.
#[derive(Clone)]
pub struct IpcSessionHandle {
    out_tx: mpsc::UnboundedSender<IpcFrame>,
    pending: Arc<Mutex<PendingState>>,
    next_id: Arc<AtomicU64>,
}

pub struct IpcSession {
    handle: IpcSessionHandle,
    event_rx: mpsc::UnboundedReceiver<IpcEvent>,
}

impl IpcSession {
    pub fn from_stream(stream: IpcStream) -> Self {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<IpcFrame>();
        let (event_tx, event_rx) = mpsc::unbounded_channel::<IpcEvent>();
        let pending = Arc::new(Mutex::new(PendingState::default()));

        let pending_reader = Arc::clone(&pending);
        let reader_task = tokio::spawn(async move {
            while let Ok(Some(frame)) = read_frame::<_, IpcFrame>(&mut reader).await {
                match frame {
                    IpcFrame::Response { id, resp } => {
                        if let Some(tx) = pending_reader
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .map
                            .remove(&id)
                        {
                            let _ = tx.send(resp);
                        }
                    }
                    IpcFrame::Event(ev) => {
                        if event_tx.send(ev).is_err() {
                            break;
                        }
                    }
                    IpcFrame::Request { .. } => {}
                }
            }
            // Connection closed: reject future requests and wake all in-flight callers cleanly.
            let mut state = pending_reader.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.map.clear();
        });

        let pending_writer = Arc::clone(&pending);
        tokio::spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                if write_frame(&mut writer, &frame).await.is_err() {
                    break;
                }
            }
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut writer).await;
            let mut state = pending_writer.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.map.clear();
            reader_task.abort();
        });

        Self {
            handle: IpcSessionHandle {
                out_tx,
                pending,
                next_id: Arc::new(AtomicU64::new(1)),
            },
            event_rx,
        }
    }

    pub async fn connect(path: &Path) -> io::Result<Self> {
        let stream = IpcClient::connect(path).await?;
        Ok(Self::from_stream(stream))
    }

    pub async fn connect_or_spawn(paths: &SwarmooPaths) -> io::Result<Self> {
        let stream = IpcClient::connect_or_spawn(paths).await?;
        Ok(Self::from_stream(stream))
    }

    pub fn handle(&self) -> IpcSessionHandle {
        self.handle.clone()
    }

    pub fn split(self) -> (IpcSessionHandle, mpsc::UnboundedReceiver<IpcEvent>) {
        (self.handle, self.event_rx)
    }

    pub async fn request(&self, req: IpcRequest) -> io::Result<IpcResponse> {
        self.handle.request(req).await
    }

    pub async fn request_with_token(
        &self,
        req: IpcRequest,
        worker_token: Option<&str>,
    ) -> io::Result<IpcResponse> {
        self.handle.request_with_token(req, worker_token).await
    }

    pub async fn subscribe_events(&self) -> io::Result<()> {
        self.handle.subscribe_events().await
    }

    pub async fn recv_event(&mut self) -> Option<IpcEvent> {
        self.event_rx.recv().await
    }
}

impl IpcSessionHandle {
    pub async fn request_with_token(
        &self,
        req: IpcRequest,
        worker_token: Option<&str>,
    ) -> io::Result<IpcResponse> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "ipc session closed",
                ));
            }
            state.map.insert(id, tx);
        }
        let frame = IpcFrame::Request {
            id,
            req,
            worker_token: worker_token.filter(|t| !t.is_empty()).map(str::to_string),
        };
        if self.out_tx.send(frame).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map
                .remove(&id);
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ipc session writer closed",
            ));
        }
        rx.await.map_err(|_| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "daemon closed ipc session")
        })
    }

    pub async fn request(&self, req: IpcRequest) -> io::Result<IpcResponse> {
        let token = env_worker_token();
        self.request_with_token(req, token.as_deref()).await
    }

    pub async fn subscribe_events(&self) -> io::Result<()> {
        match self.request(IpcRequest::SubscribeEvents).await? {
            IpcResponse::Error { code, message } => Err(io::Error::other(format!(
                "subscribe_events failed ({code}): {message}"
            ))),
            _ => Ok(()),
        }
    }
}

fn env_worker_token() -> Option<String> {
    std::env::var("SWARMOO_WORKER_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
}
