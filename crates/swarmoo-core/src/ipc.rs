use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::config::ConfigPatch;
use crate::domain::{
    BotSpawnSpec, BotState, ChatMessage, InboxNew, PaseoMode, PowEvidence, ProjectSpec, TaskSpec,
};
use crate::paths::SwarmooPaths;

pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_SPAWN_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    DaemonStop,
    GetSnapshot,
    ConfigGet,
    ConfigUpdate(ConfigPatch),
    ProjectUpsert(ProjectSpec),
    BotSpawn(BotSpawnSpec),
    BotTeardown {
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
    },
    InboxResolve {
        item_id: String,
        approved: bool,
        note: Option<String>,
    },
    BbGet {
        namespace: String,
        key: String,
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
    TaskUpsert(TaskSpec),
    PaseoStart {
        project_id: String,
        mode: PaseoMode,
        goal: String,
    },
    TaskSubmitPow {
        task_id: String,
        pow: PowEvidence,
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
    PromptList,
    PromptSave {
        role: String,
        content: String,
    },
    PromptReset {
        role: String,
    },
    PromptExportZip {
        dest: PathBuf,
    },
    PromptImportZip {
        src: PathBuf,
    },
    PromptRollback {
        backup_name: String,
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcResponse {
    Ok(serde_json::Value),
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcFrame {
    Response(IpcResponse),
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

    pub async fn send_request(stream: &mut IpcStream, req: &IpcRequest) -> io::Result<IpcResponse> {
        write_frame(stream, req).await?;
        read_frame::<_, IpcResponse>(stream).await?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::UnexpectedEof, "daemon closed ipc connection")
        })
    }

    pub async fn request(path: &Path, req: &IpcRequest) -> io::Result<IpcResponse> {
        let mut stream = Self::connect(path).await?;
        Self::send_request(&mut stream, req).await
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
