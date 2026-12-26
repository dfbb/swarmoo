# Swarmoo 系统架构与工程设计文档

> **文档状态**：已对齐（对应 `docs/PRD.md` 全部 22 项决策，已完成 Crate DAG 与跨模块契约锁定）
> **目标平台**：Windows / Linux / macOS（Rust Edition 2024，单可执行文件）

---

## 1. 总体系统拓扑

Swarmoo 采用 **Headless Daemon + 多前端客户端（GUI / TUI / Remote Web / CLI）** 解耦架构，所有形态打包为单一二进制 `swarmoo`：

```mermaid
flowchart TB
    subgraph Clients["前端与入口（同一 swarmoo 二进制）"]
        GUI["Desktop GUI<br/>egui + wgpu + dorat-vt 帧渲染 + JRPG 地图"]
        TUI["TUI<br/>ratatui + crossterm + dorat-vt"]
        CLI["Bot/User CLI & Minimal MCP<br/>swarmoo inbox/bb/chat/msg/status/mcp"]
        WEB["Remote Web SPA<br/>内嵌 xterm.js + Inbox 审批"]
    end

    subgraph Daemon["Background Daemon (swarmoo daemon, 常驻/防休眠)"]
        IPC["Local IPC<br/>Unix Socket (0600) / Win Named Pipe"]
        REMOTE["Remote Access Actor (dorat-server + dorat-tunnel)<br/>Loopback HTTP/WS + Pure-Rust CF Quick Tunnel + Ed25519 公告"]
        SCHED["Scheduler & Durable Event Queue<br/>优先级队列(人类>Admin>Bot) / 去重 / 重试 / 熔断"]
        STORE["SQLite WAL + group_commit Actor + FTS5<br/>Chat / Inbox / Blackboard(CAS) / Memory / Ledger"]
        QUOTA["Quota Monitor & Cost Optimizer<br/>sleepytoken 探针 / 模型分档 / Hot Handoff / 重置卡钩子 / Sleepytoken"]
        WT["Worktree & Sandbox Manager<br/>herdr Worktree + workspace.yaml + PATH/git shim + 进程组清理"]
        PTYMGR["PTY & State Engine (dorat-pty + dorat-vt)<br/>OSC/屏幕清单 + 轻量 Hook + 10 态状态机 + 延迟注入"]
    end

    subgraph CLIs["本机原生 Coding CLI (Bot = PTY + CLI, 1:1 绑定)"]
        T1["Tier-1: Claude Code / Codex / AGY"]
        T2["Tier-2: OpenCode / Pi / dsh-tui"]
    end

    GUI & TUI & CLI <--> IPC
    WEB <--> REMOTE
    IPC & REMOTE <--> SCHED & STORE & PTYMGR
    SCHED <--> STORE & QUOTA & WT & PTYMGR
    WT --> CLIs
    PTYMGR <--> CLIs
    CLIs -. "swarmoo CLI / 可选极简 MCP" .-> IPC
```

### 1.1 单二进制子命令规划

| 命令 | 行为 |
| :--- | :--- |
| `swarmoo` | 启动桌面 GUI（`eframe`+`wgpu`），通过 UDS/Named Pipe 自动附着已有 Daemon 或静默拉起；关闭窗口默认保留后台常驻 |
| `swarmoo tui` | 启动终端界面（`ratatui`+`crossterm`），附着 Daemon 提供鼠标/快捷键切换与直操 Bot PTY |
| `swarmoo daemon` | 显式运行/管理后台常驻服务（`run` / `stop` / `status` / `install-service` / `uninstall-service`，支持 `launchd`/`systemd`/Task Scheduler） |
| `swarmoo mcp` | 启动 stdio 极简 MCP Server（固定 7 个核心工具：`bb_get`、`bb_cas_set`、`bb_search`、`inbox_send`、`inbox_ack`、`chat_post`、`task_submit_pow`），由裸 Profile 按需挂载，内部通过 `swarmoo-core` Local IPC 直连 Daemon |
| `swarmoo inbox / bb / chat / msg / status` | 供所有 6 款 CLI 零入侵调用的结构化协作子命令（自动读取 `SWARMOO_HOME` / `SWARMOO_BOT_ID` / `SWARMOO_PROJECT_ID`；`msg` 为定向发信/发言快捷入口，`status` 同时支持轻量 CLI Hook 状态上报） |
| `swarmoo __shim <tool> [args...]` | 内部隐藏子命令：由 `~/.swarmoo/shims/<bot_id>/` 跨平台包装脚本调用，通过 Local IPC 向 Daemon 请求门禁裁决，放行后从 `SWARMOO_REAL_PATH`（剥离 shim 目录后的原始 `PATH`）执行真实二进制，防递归与跨端工具依赖 |

---

## 2. Cargo Workspace 与 `3rd/` 资产复用映射

### 2.1 参考项目复用清单

| 目标模块 | 复用来源 | 精确复用/借鉴内容 |
| :--- | :--- | :--- |
| 终端仿真与 PTY | `3rd/dorat` | 直接抽取 `ghostty-vt-sys`、`dorat-vt`、`dorat-pty`（含 Windows `conpty.dll` + `OpenConsole.exe` 回退） |
| 远程访问（无 SSH） | `3rd/dorat` | 直接抽取 `dorat-tunnel`（纯 Rust QUIC + Cap'n Proto Cloudflare Quick Tunnel）、`dorat-server` 的 `remote_access.rs`、`http.rs`、`announcement.rs`、`mqtt5.rs`、`web_assets.rs` 及 `web/`（扩展 Inbox 审批面板），移除 SSH 分支 |
| 状态检测清单 | `3rd/dorat` + `3rd/herdr` | 融合 `dorat-server/src/agent_status/` TOML 清单与 `herdr/src/detect/manifests/*.toml` + 轻量 Hook + 300ms 延迟提交/阻塞拦截 |
| Rust Daemon / SQLite / IPC | `3rd/agent-relay` + `3rd/swarmx` | 借鉴 `agent-relay` 的 UDS/Named Pipe `uds_rpc_or_spawn` 与 `group_commit.rs` 写入 Actor；借鉴 `swarmx` 的服务端签发规范黑板键与有界 PTY 通道防 ANSI 撕裂 |
| Git Worktree 隔离 | `3rd/herdr` | 借鉴 `src/worktree.rs`（`LC_ALL=C`、分支复用、Windows 脏检查、异常恢复）并扩展声明式 `workspace.yaml` 与进程组清理 |
| 裸 Profile 凭据白名单 | `3rd/headless-cli` + `3rd/cli-agent-orchestrator` | 借鉴 `headless-cli` 的 `--allow none` 各 CLI 禁用标志与最小认证白名单 + `cao` 的每终端 `--strict-mcp-config` 隔离 |
| 额度监控与夜间利用 | `3rd/sleepytoken` | 借鉴 `src/usage.rs`、`src/limits.rs`、`src/stops`（fail-closed）、`src/sources/`、`ideas::redact`、进程组/Job Object 清理与防休眠 |
| 主从协作与提示词 | `3rd/paseo` + `3rd/sandcastle` + `3rd/cli-agent-orchestrator` | 融合 Paseo 三种主从模式、`sandcastle` 模板变量/实证循环、`cao` Markdown+YAML 角色卡，统一按土豆姐 4 步法重写 |

### 2.2 Workspace Crate 分层规划

```text
swarmoo/
├── Cargo.toml
├── font/                         # 内嵌 JetBrainsMono-{Regular,Bold}.ttf
├── assets/
│   ├── sprites/                  # 构建期预烘焙 zlib BGRA8 JRPG 像素图集（头像/10表情/3场景）
│   ├── prompts/                  # 内置土豆姐风格提示词模板 (Markdown + YAML)
│   └── manifests/                # CLI 屏幕/OSC 状态检测 TOML 清单
├── web/                          # 内嵌远程 Web SPA (xterm.js + Inbox 审批)
└── crates/
    ├── ghostty-vt-sys/           # 抽自 dorat：libghostty-vt FFI；缺失预编译库/zig 时零 panic 回退
    ├── swarmoo-vt/               # 抽自 dorat-vt：安全 VT 封装与 RenderFrame（libghostty-vt FFI + 纯 Rust vte 双后端同接口）
    ├── swarmoo-pty/              # 抽自 dorat-pty：跨平台原生 PTY + Unix -pgid / Windows Job Object 进程树清理
    ├── swarmoo-core/             # 6 核心实体 DTO、10 态状态机、SwarmooPaths、脱敏工具、i18n、Local IPC 协议与 IpcClient
    ├── swarmoo-tunnel/           # 抽自 dorat-tunnel：纯 Rust CF Quick Tunnel + Ed25519 公告（彻底移除 SSH/russh）
    ├── swarmoo-store/            # SQLite WAL + group_commit Actor + FTS5 + CAS 黑板 + 持久化队列
    ├── swarmoo-worktree/         # herdr 风格 Git Worktree + workspace.yaml 引导 + 跨端 PATH/git shim 生成与策略分类
    ├── swarmoo-cli-adapter/      # Tier-1/Tier-2 CLI 适配器、裸 Profile 构造器、内嵌 TOML 状态检测器、延迟注入策略
    ├── swarmoo-quota/            # sleepytoken 额度探针、4 槽模型分档、Hot Handoff 选路、重置卡钩子、Sleepytoken 候选收集
    ├── swarmoo-memory/           # Hot/Warm/Cold 三层记忆、Repo-as-Truth、60% 轮换 handoff 组装
    ├── swarmoo-prompts/          # 内嵌土豆姐提示词注册表、ZIP 导出/快照保护导入回滚、Project Template 强制脱敏包
    ├── swarmoo-daemon/           # Scheduler、IPC Server、Remote Access Actor（build.rs 预 gzip web/）、Paseo 编排与门禁
    ├── swarmoo-mcp/              # 极简 stdio MCP Server（7 工具，仅依赖 swarmoo-core IpcClient）
    ├── swarmoo-gui/              # eframe + wgpu 桌面端（内嵌字体 + build.rs 打包 JRPG 图集 + RenderFrame 画布 + 全业务面板）
    ├── swarmoo-tui/              # ratatui + crossterm 轻量终端端（仅依赖 core/vt）
    └── swarmoo/                  # 单二进制薄入口，路由全部 CLI 子命令（各静态资源由所属领域 Crate 编译期内嵌，支持单 Crate 独立测试）
```

### 2.3 无环 Crate DAG、构建可移植性与并行开发分层

Workspace 严格保持**有向无环图（DAG）**，禁止任何前端/协议客户端 Crate（`swarmoo-mcp`、`swarmoo-gui`、`swarmoo-tui`）反向依赖 `swarmoo-daemon`，支持按 4 个并行波次无冲突推进 TDD：

- **Wave 0（零内部依赖叶子模块，可完全并行）**：
  - `ghostty-vt-sys`（`links = "ghostty-vt"`）+ `swarmoo-vt`（仅依赖 `ghostty-vt-sys`、`vte`、`unicode-width`、`smallvec`、`thiserror`）：
    - **Zig/预编译库自适应链接契约**：`ghostty-vt-sys/build.rs` 探测 `SWARMOO_GHOSTTY_VT_LIB_DIR` 或 `target/ghostty-vt/<target>/lib/` 下的静态库（Unix `libghostty-vt.a` / Windows `ghostty-vt-static.lib`，或本机存在 `zig` 时构建）；存在时静态链接并输出 `cargo:has_lib=1`，**缺失时绝不 panic**，仅输出 `cargo:has_lib=0`。`swarmoo-vt/build.rs` 读取 `DEP_GHOSTTY_VT_HAS_LIB` 切换 `--cfg has_libghostty_vt`（FFI 后端）与内嵌纯 Rust `vte` 环形缓冲网格后端，对外暴露**完全一致**的 `swarmoo-vt` 安全接口。Workspace 内除 `swarmoo-vt` 外禁止直接引用 `ghostty-vt-sys`。
  - `swarmoo-pty`（Unix `libc` `-pgid` `SIGHUP`→300ms→`SIGKILL`；Windows `windows` crate 显式启用 `Win32_System_JobObjects` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + ConPTY 回退）。
  - `swarmoo-core`（零重型 I/O 依赖的核心契约层：6 核心实体 DTO、枚举、`SwarmooPaths`、`redact_secrets`、中英双语 i18n/昵称池、Local IPC 帧协议与跨平台 `IpcClient`/`IpcListener`）。
- **Wave 1（仅依赖 `swarmoo-core` 和/或 `swarmoo-vt`，8+ 模块可完全并行开发与测试）**：
  - `swarmoo-tunnel` → `swarmoo-core`（`quinn` + `rustls`/`ring`/`webpki-roots` + 预编码 `capnp_wire.rs`；**零 `russh`、零 `native-tls`、零编译期 `capnp` CLI 依赖**）。
  - `swarmoo-store` → `swarmoo-core`（`rusqlite` `["bundled"]` 自带 C SQLite + FTS5，仅需系统 C 编译器）。
  - `swarmoo-worktree` → `swarmoo-core`。
  - `swarmoo-cli-adapter` → `swarmoo-core`, `swarmoo-vt`。
  - `swarmoo-quota` → `swarmoo-core`。
  - `swarmoo-prompts` → `swarmoo-core`。
  - `swarmoo-mcp` → `swarmoo-core`。
  - `swarmoo-tui` → `swarmoo-core`, `swarmoo-vt`。
  - `swarmoo-gui` → `swarmoo-core`, `swarmoo-vt`（Linux 下 `eframe`/`winit` 走 `wayland`+`x11` 运行期 `dlopen` + `wgpu`；托盘/状态栏控制使用窗口内状态栏 + 纯 Rust D-Bus SNI 如 `ksni`，文件选择若启用走 `rfd` `xdg-portal`，**严禁引入 `gtk-sys` 或 `libayatana-appindicator-sys` 等需额外 `-dev` 头文件的 C 绑定**；构建期 `build.rs` 离线确定性打包 zlib BGRA8 JRPG 像素图集）。
  - `swarmoo-memory` → `swarmoo-core`, `swarmoo-store`（紧随 `swarmoo-store` DTO 就绪即可并行）。
- **Wave 2（后端运行时枢纽）**：
  - `swarmoo-daemon` → `swarmoo-core`, `swarmoo-vt`, `swarmoo-pty`, `swarmoo-tunnel`, `swarmoo-store`, `swarmoo-worktree`, `swarmoo-cli-adapter`, `swarmoo-quota`, `swarmoo-memory`, `swarmoo-prompts`（`build.rs` 使用 `flate2` 直接预压缩纯静态 `web/`，**零 `npm`/`node` 构建期依赖**）。
- **Wave 3（单二进制聚合入口）**：
  - `swarmoo` → `swarmoo-core`, `swarmoo-daemon`, `swarmoo-mcp`, `swarmoo-gui`, `swarmoo-tui`。

### 2.4 核心跨模块接口（Deep-Module Seams）与测试端口锁定

遵循 Deep Module 原则：仅单一实现的内部子系统直接暴露精简结构体接口（拒绝无意义的冗余 Trait 包装）；**仅在存在「生产实现 + 确定性测试替身」双适配器的 3 个 Daemon 外部边缘定义 Trait 端口**：

```rust
// 1. swarmoo-core：核心枚举、路径、IPC 协议与统一 PTY 字节流契约
pub enum BotRole { Human, Admin, Worker, Reviewer }
pub enum BotState { Idle, Thinking, Coding, Running, Communicating, Reviewing, WaitingHuman, Done, Error, Sleeping }
pub enum SafetyMode { Tiered, Yolo }
pub enum ModelSlot { Planner, Coder, Reviewer, AutomationSummarizer }
pub enum EngineKind { ClaudeCode, Codex, Agy, OpenCode, Pi, DshTui } // 前 3 为 Tier-1，后 3 为 Tier-2
pub enum PaseoMode { PlanAndDelegate, LeadSidekick, ExecutorAdvisor }
pub enum JrpgTheme { HeroesDemonLord, Office, Classroom }

pub struct SwarmooPaths { /* 基于 SWARMOO_HOME 或用户主目录解析 ~/.swarmoo/*，CWD=/ 安全 */ }
pub fn redact_secrets(input: &str) -> String; // 供 Sleepytoken ideas::redact 与 Template 脱敏共用

// Local IPC 请求/响应/流事件（Unix 0600 UDS / Windows Named Pipe；IpcClient::connect_or_spawn 通过 current_exe() daemon run 自动拉起）
pub enum IpcRequest {
    Ping, DaemonStop, GetSnapshot,
    ConfigGet, ConfigUpdate(ConfigPatch),            // 全局 config.toml、4 槽分档、可选 LLM API、重置卡钩子、Sleepytoken 开关
    ProjectUpsert(ProjectSpec), BotSpawn(BotSpawnSpec), BotTeardown { bot_id: String },
    BotHookReport { bot_id: String, state_hint: BotState }, // 轻量 CLI Hook 状态上报（swarmoo status --report）
    PtyAttach { bot_id: String, cols: u16, rows: u16 },
    PtyInput { bot_id: String, bytes: Vec<u8> },      // 含 0x03 Ctrl+C 直通硬打断
    PtyResize { bot_id: String, cols: u16, rows: u16 },
    ChatPost { project_id: String, channel_id: String, sender_id: String, content: String },
    ChatList { project_id: String, channel_id: String, limit: usize },
    InboxSend(InboxNew), InboxList { scope: String, project_id: Option<String>, bot_id: Option<String> },
    InboxResolve { item_id: String, approved: bool, note: Option<String> },
    BbGet { namespace: String, key: String },
    BbCasSet { namespace: String, key: String, expected_version: u64, value_json: String, updated_by: String },
    BbSearch { project_id: String, query: String, tier: Option<String>, limit: usize }, // FTS5 查询自动做双引号词元转义防语法错误
    TaskUpsert(TaskSpec), PaseoStart { project_id: String, mode: PaseoMode, goal: String },
    TaskSubmitPow { task_id: String, pow: PowEvidence },
    ShimCheck { bot_id: String, program: String, args: Vec<String>, cwd: PathBuf },
    QuotaProbeNow, SleepytokenTick { project_id: String },
    PromptList, PromptSave { role: String, content: String }, PromptReset { role: String },
    PromptExportZip { dest: PathBuf }, PromptImportZip { src: PathBuf }, PromptRollback { backup_name: String },
    TemplateExport { project_id: String, dest: PathBuf }, TemplateImport { src: PathBuf, repo_path: PathBuf },
    RemoteToggle { enabled: bool, password: Option<String> },
}
pub enum IpcResponse {
    Ok(serde_json::Value),
    CasConflict { current_version: u64, current_value_json: String },
    ShimVerdict { allow: bool, extra_args: Vec<String>, reason: Option<String> },
    Error { code: String, message: String },
}
pub enum IpcEvent {
    PtySnapshot { bot_id: String, cols: u16, rows: u16, vt_replay: Vec<u8> },
    PtyOutput { bot_id: String, seq: u64, data: Vec<u8> },
    BotStateChanged { bot_id: String, state: BotState },
    InboxUpdated { item_id: String, scope: String },
    ChatMessageAdded(ChatMessage),
}

// 2. swarmoo-vt：统一终端接口（GUI / TUI / Daemon 共用）
// Terminal::feed(&mut self, bytes: &[u8]) + render_frame(&mut self) -> RenderFrame
// + format_plain_active_screen(&self) -> String + encode_paste(&str) -> Vec<u8>

// 3. swarmoo-daemon 底部仅有的 3 个双适配器测试端口（DaemonDeps，供 DaemonHarness 注入）
pub trait PtyBackend: Send + Sync {
    fn spawn(&self, opts: PtySpawnOpts, on_output: Box<dyn FnMut(PtyOutputMsg) + Send>) -> io::Result<Box<dyn PtySession>>;
} // 适配器 1：NativePtyBackend(swarmoo-pty)；适配器 2：ScriptedPtyBackend（确定性假 CLI/OSC/错误注入）

pub trait ProbeEnv: Send + Sync {
    fn now_utc(&self) -> DateTime<Utc>;
    fn run_probe_cmd(&self, program: &str, args: &[&str], env: &[(String, String)]) -> io::Result<(i32, Vec<u8>)>;
    fn quota_roots(&self) -> QuotaRoots;
} // 适配器 1：OsProbeEnv；适配器 2：FixtureProbeEnv（可控时钟 + 合成 .jsonl/.zst/agy usage/钩子夹具）

// 端口 3：直接复用 swarmoo_tunnel::TunnelBackend（DefaultTunnelBackend vs 环回测试后端）
```

---

## 3. 核心子系统详细设计

### 3.1 数据存储与 Blackboard CAS（`swarmoo-store`）
- **单文件 SQLite WAL**：`~/.swarmoo/swarmoo.db`（`rusqlite` bundled + `FTS5`），参考 `agent-relay` 使用单一 `group_commit` 写入 Actor 合并高频事件与消息提交，配合只读 WAL 连接池支撑 GUI 零卡顿查询。
- **核心表结构**：
  - `projects`（主仓路径、只读关联仓列表、安全模式 `tiered|yolo`、主题、模板来源、项目级 `config_json` 承载 4 槽模型分档覆盖与 Sleepytoken 数据源开关）
  - `bots`（身份、昵称、像素头像 ID、引擎、角色 `human|admin|worker|reviewer`、模型槽位 `planner|coder|reviewer|automation_summarizer`、可选 Bot 级 `safety_mode` 覆盖、账号配置 `account_profile`、`mcp_enabled`、10 态状态、Worktree 路径、裸 Profile 配置）
  - `chat_messages`（`project_id`, `channel_id`（`main` 或 `swarm:<task_id>`）, `sender_bot_id`, `priority`, `content`, `created_at`）
  - `inbox_items`（`scope` `user|bot`, `target_bot_id`, `project_id`, `category` `decision|approval|blocker|deliverable|request|error|wake`, `status`, `payload_json`, `pow_evidence_json`, `priority`, `created_at`）
  - `blackboard_entries`（`namespace` `project:<id>|swarm:<id>|bot:<id>`, `key`, `version`, `value_json`, `updated_by`, `updated_at`）— 写入严格执行原子 CAS：`UPDATE ... SET value_json = ?, version = version + 1 WHERE namespace = ? AND key = ? AND version = ?`，冲突返回最新版本由调用方合并重试。
  - `blackboard_tasks`（任务看板结构化视图：依赖 DAG、`assignee_bot_id`、异构 `reviewer_bot_id`、分支、状态、`pow_status`、`pow_evidence_json`、审校轮次）
  - `event_queue`（`dedup_key` UNIQUE、事件类型、`priority`（人类=100、Admin=50、Worker=10）、`attempts`、`next_retry_at`、`status` `pending|processing|done|dead`）
  - `memory_entries` + `memory_fts`（三层记忆索引）
  - `cost_ledger`（按 Project/Bot/角色/模型/窗口记录消耗、触发原因与熔断事件）

### 3.2 优先级调度、人类软抢占与持久化事件队列（`swarmoo-daemon`）
- **唯一 Scheduler**：按 `(priority DESC, created_at ASC)` 消费 `event_queue`；所有外部唤醒均经过 `dedup_key` 去重与指数退避重试，Daemon 重启后无缝恢复未完成事件。
- **人类软抢占路径**：人类在 Chat、Inbox 或快捷指令栏输入时，事件以最高优先级（100）入队，Scheduler 暂停同一目标 Bot 的低优任务派发，在目标 Bot 脱离瞬态原子执行或进入可输入态时第一时间注入人类指令；若用户需立即中断，可在 GUI/TUI 终端画布直接发送 `Ctrl+C`（`0x03`）硬打断。
- **反剧场与硬熔断器**：
  - 全部多 Bot 协作（含同引擎）走 Blackboard + Inbox，Scheduler 统一追踪每条任务链的轮次与错误指纹。
  - 若同一 Bot 出现 **连续 3 次同类错误**、超出最大轮次/单任务预算或长时间无有效进展，熔断器自动冻结该 Bot（置为 `Error`），落盘现场快照并向全局 User Inbox 写入一条高优 `blocker` 事件。

### 3.3 Coding CLI 适配、裸 Profile 与安全门禁（`swarmoo-cli-adapter` & `swarmoo-worktree`）
- **裸 Profile 构造器**：为每个开启裸 Profile 的 Bot 生成隔离运行目录 `~/.swarmoo/profiles/<bot_id>/`，并向所有 Bot PTY 显式注入 `SWARMOO_HOME`、`SWARMOO_BOT_ID`、`SWARMOO_PROJECT_ID` 与 `SWARMOO_REAL_PATH`（确保 Tier-2 覆盖 `HOME` 时子命令与 shim 仍精准定位 Daemon IPC）：
  - **Claude Code**：`--strict-mcp-config`（空或仅挂载 `swarmoo mcp`）`--disable-slash-commands --setting-sources ""`，设 `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`，仅软链/复制白名单登录态并禁用原生子 Agent 提示。
  - **Codex**：独立 `CODEX_HOME`（仅含白名单 `auth.json` + 精简 `config.toml`），传 `--ignore-user-config --ignore-rules -c project_doc_max_bytes=0 --disable multi_agent --disable plugins --disable skills --disable memories`。
  - **AGY**：独立配置环境，仅保留登录态与安全参数，禁用无关扩展与原生 `/swarm` 派发。
  - **Tier-2（OpenCode / Pi / dsh-tui）**：隔离 `HOME`/配置环境变量，保留登录凭据并清理扩展插件路径。
- **双层安全门禁**：
  1. Tier-1 原生只读/工作区写沙箱标志（如 Claude/AGY sandbox + deny 规则、Codex `workspace-write`；`Reviewer` 与记忆压缩会话强制 `read-only` 禁用写工具）。
  2. 全 6 款 CLI 统一注入临时 **`PATH` Wrapper / git shim**（位于 `~/.swarmoo/shims/<bot_id>/` 置顶于 `PATH`，同时导出剥离 shim 目录后的 `SWARMOO_REAL_PATH` 防自递归）：包装脚本跨端统一回调 `<current_exe> __shim <tool> "$@"`（Windows 为 `.cmd`）；只读会话（`Reviewer` / 记忆压缩）直接拒绝写与变更类命令；非 YOLO 模式下通过 Local IPC `ShimCheck` 拦截 `git push`、合并主分支、`git reset --hard`、跨 Worktree 删除及超出 `workspace.yaml` `write_allowlist` 的 `git commit`（`write_allowlist` 同时在 `TaskSubmitPow` 通过 `git status --porcelain` / `git diff --name-only` 二次硬校验，`readonly_mounts` 设为只读文件权限），挂起并推送至全局 User Inbox，经人类点击「批准」后才从 `SWARMOO_REAL_PATH` 放行真实程序执行（对 `git` 自动前置 `-c core.fsmonitor=false -c core.hooksPath=/dev/null` 防仓内恶意钩子）。
- **状态检测与投递**：融合 `dorat-vt` 终端栅格快照 + OSC 标题/序列 + TOML 屏幕清单 + CLI 轻量 Hook，统一归一化输出 10 态；向 PTY 注入指令前校验非 `WaitingHuman` 阻塞态，采用括号粘贴 + 300ms 延迟发送回车（兼容 Windows ConPTY 突发粘贴边界）。

### 3.4 三层记忆与抗上下文腐烂（`swarmoo-memory`）
- **Hot 注入器**：每次启动或轮换会话时，自动装配 ≤1.5K tokens 的紧凑首屏上下文（Project 约束 + 当前 Blackboard 活跃指针 + 角色卡）。
- **Warm 检索器**：通过 `swarmoo bb get/search` 或极简 MCP 工具按需查询 SQLite FTS5 与仓内 `SPEC/ADR/NOTES`，按需召回片段而非全量灌入。
- **上下文轮换器**：追踪 Bot 会话长度/轮次（默认达到 ~60% 预算或里程碑完成时），触发只读无工具压缩流程生成结构化 `handoff.md`（目标、已完成实证、剩余项、关键文件路径），重置 PTY 会话并注入 `handoff.md` 续跑。

### 3.5 额度监控、Hot Handoff 与 Sleepytoken（`swarmoo-quota`）
- **探针调度**：Daemon 级统一轮询与按需探测（避免多窗口 N× 重复扫盘），复用 `sleepytoken` 的 Codex/Claude/AGY 精读器与日志限流匹配器，支持外部 `[stops.<engine>]` fail-closed 钩子与可插拔重置卡命令钩子。
- **Hot Handoff 故障切换**：当运行中 Bot 触发限流或触及 `reserve_percent` 时，Scheduler 自动触发 checkpoint commit + 生成 `handoff.md` → 按成本优先级从备用账号（不同 `config_dir`/`CODEX_HOME`）或同级备用引擎拉起新 Worker 接手同一 Worktree 分支无缝续跑。
- **Sleepytoken 引擎**：默认关闭；开启后仅扫描用户勾选的数据源，强制经 `ideas::redact` 脱敏，在距重置 ≤2h 且余量 ≥20% 时调用低价 Picker 筛选未实现想法，仅调度 Tier-1 沙箱引擎（可配置放开）在 `sleepytoken/<date>-<idea>` Worktree 分支闭环实现并附 PoW 报告进入人类 Inbox。

### 3.6 桌面 GUI（`egui`+`wgpu`）、TUI 与交互式 JRPG 地图
- **统一 PTY 字节流与双端本地 `swarmoo-vt` 副本契约**：Daemon 为每个 Bot 维护权威 `swarmoo-vt::Terminal`（用于 10 态检测与重放快照），并通过 Local IPC 与 Remote WebSocket 推送有界 `PtySnapshot` + `PtyOutput` 原始 VT 字节流；Remote Web 的 `xterm.js` 直接消费该字节流，而 `swarmoo-gui` 与 `swarmoo-tui` 在客户端进程内喂给本地 `swarmoo-vt::Terminal` 副本并直接消费 `RenderFrame`（零跨进程大帧序列化开销，支撑 10k 行长日志 <50ms 虚拟化滚动、本地选区与 `KeyEncoder` 模式同步）。
- **桌面 GUI 渲染**：
  - 使用 `eframe` + `wgpu` 实现 Win/Linux/macOS 统一 GPU 渲染与单文件内嵌字体（`JetBrainsMono` + 系统 CJK/Emoji 回退）。
  - **嵌入式终端组件**：直接消费本地 `swarmoo-vt::Terminal` 生成的 `RenderFrame` 在自定义 `egui` 画布上绘制字符网格、光标、选区与 IME 组合输入，零 WebView 开销，支持虚拟化长日志（10k 行 <50ms 响应）。
  - **JRPG 像素协作地图**：加载构建期 `include_bytes!` 内嵌的 zlib 压缩 BGRA8 sprite atlas（角色 10 表情帧 + 人类超级 Bot + 3 套场景背景 + 消息气泡粒子），以 2D 像素画布渲染；通过纯函数命中测试（`hit_test_map`）绑定点击交互——点击 Bot 切换聚焦 PTY，点击飞行消息气泡弹窗直达对应 Chat/Inbox 条目。
- **TUI**：基于 `ratatui` + `crossterm`，订阅 Daemon `PtySnapshot`/`PtyOutput` 驱动本地 `swarmoo-vt::Terminal` 渲染 `RenderFrame` 单元格与 Bot 列表，完整支持鼠标点击标签/滚动及快捷键切换与直操 PTY（可通过 `ratatui::backend::TestBackend` 无头验证）。
- **Remote Web**：复用 `dorat-server/build.rs` 预 gzip 静态资源表，在原有 `xterm.js` 终端界面旁增加轻量 **Global Inbox 审批抽屉**，通过同一二进制 WebSocket 信道接收审批事件与回传批准/驳回指令。

### 3.7 提示词与模板包（`swarmoo-prompts`）
- 内置提示词按角色分层嵌入二进制，全部遵循土豆姐 4 步法（复述对齐、极限目标、实证对抗验收、沉淀转门禁）。
- 用户自定义修改落盘至 `~/.swarmoo/prompts/`；导出为 `prompts.zip`；导入覆盖前自动备份至 `~/.swarmoo/backups/prompts-<timestamp>.zip`。
- Project Template 导出经脱敏管道校验（拒绝包含绝对路径、`.env`、密钥正则匹配项与聊天流水），确保开箱可分享。

---

## 4. 本地目录规范（`~/.swarmoo/`）

```text
~/.swarmoo/                       # 可通过 SWARMOO_HOME 覆盖
├── config.toml                   # 全局配置（安全默认、模型分档、远程开关、可选 LLM API、重置卡钩子）
├── swarmoo.db                    # SQLite WAL 核心数据库（Chat/Inbox/Blackboard/Queue/Memory/Ledger）
├── daemon.sock                   # Unix IPC Socket (0600)（Windows 使用 Named Pipe）
├── daemon.pid                    # 后台服务锁与进程标识
├── prompts/                      # 全局提示词目录（Markdown + YAML frontmatter）
├── templates/                    # 导入/导出的 Project Templates
├── profiles/<bot_id>/            # 裸 Profile 隔离运行目录（仅含白名单凭据与最小配置）
├── shims/<bot_id>/               # 分级门禁临时 PATH / git shim
├── worktrees/<project>/<slug>/   # herdr 风格任务/Worker 隔离 Worktree
├── backups/                      # 提示词 ZIP 覆盖前自动时间戳快照
└── logs/                         # 按天轮转的 Daemon 诊断日志
```

---

## 5. 架构质量与验证门禁

1. **零外泄与零遥测**：除用户主动开启 `dorat-tunnel` 远程通道或配置可选外部 LLM API 外，Daemon 不发起任何外联请求。
2. **契约与并发测试**：针对 Blackboard CAS 并发写入、Event Queue 去重/重启恢复、Worktree 创建/清理/孤儿进程回收、`PATH`/git shim 拦截与 PoW 门禁提供自动化集成测试。
3. **跨平台构建验证**：CI 覆盖 `x86_64/aarch64` macOS、Linux、Windows 三端单二进制打包与资源内嵌自检（`CWD=/` 零相对路径假设启动通过）。
