# Swarmoo 系统架构与工程设计文档

> **文档状态**：已对齐（对应 `docs/SCHEDULER-AND-SKILLS-SPEC.md`、`docs/adr/0002..0004`、`GLOSSARY.md` 与 `AGENTS.md`）
> **目标平台**：Windows / Linux / macOS（Rust Edition 2024，单可执行文件）

---

## 1. 总体系统拓扑

Swarmoo 采用 **Headless Daemon + 双轨执行器（Track-1 PTY Bot + Track-2 Headless Worker）+ 统一能力库（Prompts / Skills / Scenarios）+ 多前端客户端（GUI / TUI / Remote Web / CLI / MCP）** 解耦架构，全部打包为单一二进制 `swarmoo`：

```mermaid
flowchart TB
    subgraph Clients["前端与入口（同一 swarmoo 二进制）"]
        GUI["Desktop GUI<br/>egui + wgpu + Settings -> Capabilities + Kanban Risk Lanes"]
        TUI["TUI<br/>ratatui + crossterm (Bot PTY + Read-Only Worker Run)"]
        CLI["Unified CLI & 17-Tool MCP<br/>skill / prompt / scenario / capability / task / worker / chat / inbox / bb"]
        WEB["Remote Web SPA<br/>内嵌 xterm.js + Inbox 审批"]
    end

    subgraph Daemon["Background Daemon (swarmoo daemon, Notify + 3s 维护)"]
        IPC["Local IPC<br/>Unix Socket (0600) / Win Named Pipe"]
        DEBUG["Local Web Debug API<br/>127.0.0.1:7788 (与 GUI / docs/api.md 三方同步)"]
        REMOTE["Remote Access Actor<br/>Loopback HTTP/WS + Pure-Rust CF Quick Tunnel"]
        SCHED["Deterministic Scheduler (scheduler.rs)<br/>DAG + Risk Lanes A/B/C + Race + EngineRouter + Adjudication"]
        LEASE["ScopeLeaseTable (lease.rs)<br/>逻辑 scope + write_allowlist 前缀/glob 互斥锁"]
        RATCHET["RatchetExecutor (ratchet.rs)<br/>冻结 bundle.ratchets + 未受信脚本阻断 + .swarmoo/** 写保护"]
        WORKERS["WorkerBackend (worker_runner.rs)<br/>Headless CLI + NDJSON 归一化 + WorkerLogProjector"]
        BOTHUB["BotHub (bot_hub.rs)<br/>Track-1 常驻 PTY Bot + Hot Handoff + 60% 上下文轮换"]
        COLLAB["Collab & Capabilities (collab.rs)<br/>Chat @mention / Inbox / Blackboard CAS / Skill Telemetry"]
        STORE["SQLite WAL v2 (swarmoo-store)<br/>tasks v2 / worker_runs / scope_leases / bindings / trust / telemetry"]
        CAPS["CapabilityLibrary (swarmoo-capabilities)<br/>Project > Global > Builtin + 4 层合并 + @vN 回滚 + 不可变 bundle"]
    end

    subgraph CLIs["本机原生 Coding CLI"]
        T1["Track-1 PTY Bot: 6 款 CLI (Claude/Codex/AGY/OpenCode/Pi/dsh-tui)"]
        T2["Track-2 Headless Worker: Claude 2.1.352 / Codex 0.180.0 / AGY 1.6.4"]
    end

    GUI & TUI & CLI <--> IPC
    DEBUG <--> IPC
    WEB <--> REMOTE
    IPC & REMOTE <--> SCHED & BOTHUB & COLLAB
    SCHED <--> LEASE & RATCHET & WORKERS & STORE & CAPS
    BOTHUB <--> STORE & CAPS & T1
    WORKERS <--> T2
    COLLAB <--> STORE & CAPS
```

### 1.1 单二进制子命令

| 命令 | 行为 |
| :--- | :--- |
| `swarmoo` | 启动桌面 GUI（`eframe`+`wgpu`），附着或静默拉起 Daemon；顶部导航固定为 `Projects \| Bots \| Chat \| Kanban \| Inbox \| Settings` |
| `swarmoo tui` | 启动终端界面（`ratatui`+`crossterm`），支持常驻 Bot PTY 交互与只读 Worker Run 终端流查看 |
| `swarmoo daemon` | 后台服务管理（`run` / `stop` / `status` / `install-service` / `uninstall-service`），内置 `127.0.0.1:7788` Web Debug API（`--debug-api-port`/`--debug-api-cors`/`--debug-api-token`） |
| `swarmoo mcp` | 启动 stdio **17 工具** MCP Server（新增 `skill_list`、`skill_read`；更新 `task_create`、`task_review`、`task_list`；直连统一 `IpcRequest`） |
| `swarmoo skill / prompt / scenario / capability` | 管理统一能力库（列表、读取、保存、外部 `SKILL.md` 目录导入、脚本信任审批、`@vN` 历史回滚、4 层绑定与 Effective Context Preview） |
| `swarmoo task / worker` | 创建/管理 Risk Lane (`fast`/`standard`/`full`)、Race 双工作树、DAG 依赖、结构化 `BLOCKER`/`NIT` 审校、人工 `Accept`/`Drop` 裁决、冻结 Ratchets 及 Worker Run 日志/取消 |
| `swarmoo inbox / bb / chat / msg / bot / project / status` | 协作与发现命令（支持跨项目 `@<proj>:<bot>` 与 `project list`；`RequestContext` 统一解析 `SWARMOO_PROJECT_ID` / `SWARMOO_BOT_ID` / `SWARMOO_RUN_ID` / `SWARMOO_BUNDLE_HASH`） |
| `swarmoo __shim <tool> [args...]` | 内部隐藏子命令：由 `PATH` shim 回调 Daemon 进行分级安全门禁裁决 |

---

## 2. Clean-Break Workspace Crate DAG

已彻底移除 `crates/swarmoo-prompts`、`BotRole::Human`、`CollabOp`/`PostFilter`、单体 `engine.rs`、`100ms` 轮询以及 stdout `error:` 正则熔断器：

```text
swarmoo/
├── Cargo.toml
├── font/                         # 内嵌 JetBrainsMono-{Regular,Bold}.ttf
├── assets/
│   ├── prompts/                  # 7 个内置 lean 角色 Prompt (YAML frontmatter + Markdown)
│   ├── skills/                   # 4 个内置可组合 Skill (check-changed, deslop, tdd-seam, adversarial-review)
│   ├── scenarios/                # 3 个内置 Scenario (bugfix-fast, feature-standard, critical-full)
│   ├── sprites/                  # 构建期预烘焙 zlib BGRA8 JRPG 像素图集
│   └── manifests/                # Track-1 PTY CLI 状态检测 TOML 清单
├── web/                          # 内嵌远程 Web SPA (xterm.js + Inbox 审批)
└── crates/
    ├── ghostty-vt-sys/           # libghostty-vt FFI（缺失时零 panic 回退）
    ├── swarmoo-vt/               # 安全 VT 封装与 RenderFrame
    ├── swarmoo-pty/              # 跨平台 PTY + Unix -pgid / Windows Job Object 清理
    ├── swarmoo-core/             # DTO、10 态 TaskStatus、RiskLane、统一 IpcRequest、精简 RequestContext
    ├── swarmoo-tunnel/           # 纯 Rust CF Quick Tunnel（零 SSH/russh）
    ├── swarmoo-store/            # SQLite WAL v2 + group_commit + FTS5 + v1->v2 迁移 + bindings/trust/telemetry
    ├── swarmoo-worktree/         # Git Worktree + workspace.yaml + PATH/git shim 策略门禁
    ├── swarmoo-cli-adapter/      # Track-1 Bare Profile PTY + Track-2 Headless LaunchPlan & NDJSON Normalizer
    ├── swarmoo-quota/            # 额度探针、4 槽模型分档、Hot Handoff、Sleepytoken
    ├── swarmoo-capabilities/     # NEW：纯文件系统 3 层能力库 + 4 层合并 + 不可变 bundle + 外部导入 + 模板包
    ├── swarmoo-memory/           # 5 优先级 2,500-token Hot Memory（预留 on_demand 索引）+ 轮换 handoff
    ├── swarmoo-daemon/           # core.rs / scheduler.rs / lease.rs / ratchet.rs / worker_runner.rs / bot_hub.rs / collab.rs / server.rs / debug_api.rs
    ├── swarmoo-mcp/              # 17 工具 stdio MCP Server
    ├── swarmoo-gui/              # eframe + wgpu (Settings -> Capabilities + Kanban Risk Lanes + Worker Terminal + Adjudication)
    ├── swarmoo-tui/              # ratatui 终端端（常驻 Bot PTY + 只读 Worker Run 流）
    └── swarmoo/                  # 单二进制薄 CLI 入口
```

---

## 3. 核心深模块与双适配器接缝（Deep Modules & Seams）

| 深模块 | 生产适配器 | 确定性测试替身 | 核心职责 |
| :--- | :--- | :--- | :--- |
| `CapabilityLibrary` (`swarmoo-capabilities`) | 本地文件系统 + 内置资产（零 SQLite 依赖） | Tempdir + 内置资产 | `Project > Global > Builtin` 优先级、YAML frontmatter 校验与剥离、4 层合并（`Global -> Project+Scenarios -> Role -> Bot -> Task`）、冻结 `.swarmoo/ratchets.yaml`、SHA-256 不可变 `bundle_hash`、symlink 安全外部导入、append-only `@vN` 回滚 |
| `Scheduler` (`scheduler.rs`) | `NativeWorkerBackend` + `NativeRatchetRunner` + `OsCliProbe` | `ScriptedWorkerBackend` + `ScriptedRatchetRunner` + `StaticCliProbe` | DFS 3-color DAG 环检测、下游 `Blocked -> Pending` 级联解锁、Risk Lanes A/B/C、Race 双 Worktree 与胜者合并/败者清理、异构审校路由与单引擎回退/确认、审校漏调 `task_review` 1x 自动续跑防卡死、`RatchetSingleFlight` 防重入 |
| `ScopeLeaseTable` (`lease.rs`) | 内存中 + SQLite `scope_leases` 持久化 | 独立单元测试 | Git 与非 Git 项目通用的逻辑 `scope` 与规范化 `write_allowlist` 前缀/glob 互斥锁；启动自动对账回收崩溃租约 |
| `RatchetExecutor` (`ratchet.rs`) | `NativeRatchetRunner`（Unix `killpg` 超时强杀） | `ScriptedRatchetRunner`（支持 `enqueue_result`） | 仅执行启动前冻结的 `bundle.ratchets`；无条件保护 `.swarmoo/**` 禁止 Worker 篡改；按 `primary_repo` `HEAD` 或非 Git `FileSnapshot` 校验已提交与未提交变更；fail-closed 扫描相对/绝对未受信 `scripts/` |
| `WorkerBackend` (`worker_runner.rs`) | `NativeWorkerBackend`（`stdin=null` + `setpgid`/`killpg` + `.jsonl` 落盘） | `ScriptedWorkerBackend` | 统一驱动 `claude 2.1.352`、`codex 0.180.0`（全旗标前置 `resume`）、`agy 1.6.4`（Reviewer `--mode plan` 无 `--sandbox`），经 `WorkerLogProjector` 投影为只读 `swarmoo_vt::Terminal` 流 |
| `PtyBackend` (`pty_backend.rs`) | `NativePtyBackend` | `ScriptedPtyBackend` | Track-1 常驻交互式 PTY Bot（`ProjectUpsert` 默认 `spawn_admin: false`，仅显式请求时创建） |

---

## 4. 事件驱动循环与安全不变量

1. **零轮询事件循环（`server.rs`）**：使用 `tokio::sync::Notify` 响应所有任务、审校、裁决、Worker 完成、Inbox 与额度变更事件，辅以 `3s` 低频维护定时器（`config.scheduler.maintenance_interval_secs`）。
2. **结构化审校与 `Accept/Drop` 裁决**：每条 `BLOCKER` 必须含 `file`、`line >= 1` 与 `rationale`（否则 `400 invalid_blocker_finding`）；`NIT` 永不阻塞完成；最多 1 次自动返工（2 轮硬上限），人工 `Drop` 最后一条活跃 `BLOCKER` 立即放行至 `Done` 并释放租约。
3. **5 优先级 Hot Memory（`2,500` tokens）**：顺序为剥离 frontmatter 的 Role Prompt → Assignment & Project Constraints → `Always` Skills（按需截断）→ 受保护的 `on_demand` 1 行 Skill 索引（`250` tokens 预留）→ Blackboard 活跃指针（`100` tokens 预留）。
4. **本地安全边界**：Web Debug API 严格绑定 `127.0.0.1`（默认禁用通配 CORS）；`GET /api.md`、`debug_api.rs`、`debug_api_contract.rs` 与 `swarmoo-gui` 三方同步；旧路由 `/api/v1/prompts*` 已删除并返回 `404`。
5. **自动化验证矩阵**：
   - `crates/swarmoo-daemon/tests/daemon_seam.rs`（Scheduler、DAG、Race、Ratchet 修复、防卡死、能力库与常驻 Bot）
   - `crates/swarmoo-daemon/tests/debug_api_contract.rs`（HTTP 契约、`api.md` 路由对齐、`127.0.0.1` 绑定）
   - `crates/swarmoo-daemon/tests/ten_project_collab_suite.rs`（10 项目确定性协作套件，随 `cargo test --workspace` 自动运行）
   - `tests/e2e/ten_project_live.sh`（`mac-host` 真实 3 引擎 10 项目基准脚本）

---

## 5. 本地目录规范（`~/.swarmoo/`）

```text
~/.swarmoo/                       # 可通过 SWARMOO_HOME 覆盖
├── config.toml                   # 全局配置（hot_token_budget=2500, scheduler, 4 槽分档）
├── swarmoo.db                    # SQLite WAL v2 数据库
├── daemon.sock                   # Unix IPC Socket (0600)（Windows Named Pipe）
├── prompts/                      # 全局 Prompt 覆盖
├── skills/                       # 全局 Skill 覆盖与导入包
├── scenarios/                    # 全局 Scenario 覆盖
├── bundles/<bundle_hash>.json    # SHA-256 不可变能力快照（含冻结 ratchets）
├── .versions/<kind>/<id>/v<N>/   # append-only 版本历史快照
├── profiles/<bot_or_run_id>/     # 隔离运行目录与 hot_context.md
├── shims/<bot_or_run_id>/        # PATH / git shim 安全门禁
├── worktrees/<project>/<slug>/   # 隔离 Git Worktree（含 Race -race-a / -race-b）
└── logs/
    └── workers/<run_id>.jsonl    # Headless Worker 原始 NDJSON 审计日志
```
