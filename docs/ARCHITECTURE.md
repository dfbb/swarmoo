# Swarmoo 系统架构与工程设计文档

> **文档状态**：已对齐（对应 `docs/SCHEDULER-AND-SKILLS-SPEC.md`、`docs/ORCHESTRATION-STRATEGIES-SPEC.md`、`docs/adr/0001..0006`、`GLOSSARY.md` 与 `AGENTS.md`）
> **目标平台**：Windows / Linux / macOS（Rust Edition 2024，单可执行文件）

---

## 1. 总体系统拓扑

Swarmoo 采用 **Headless Daemon + 双轨执行器（Track-1 PTY Bot + Track-2 Headless Worker）+ 多智能体编排引擎（`OrchestrationEngine`: `Boost` / `Swarm` / `Teamwork` / `Goal` 别名）+ 统一能力库（Prompts / Skills / Scenarios）+ 多前端客户端（GUI / TUI / Remote Web / CLI / 25-Tool MCP）** 解耦架构，全部打包为单一二进制 `swarmoo`：

```mermaid
flowchart TB
    subgraph Clients["前端与入口（同一 swarmoo 二进制）"]
        GUI["Desktop GUI<br/>egui + wgpu + Kanban (Tasks | Runs | Blackboard) + Inbox"]
        TUI["TUI<br/>ratatui + crossterm (Bot PTY + Read-Only Worker/Orchestration)"]
        CLI["Unified CLI & 25-Tool MCP<br/>orchestrate / goal / skill / prompt / scenario / task / worker / inbox / bb"]
        WEB["Remote Web SPA<br/>内嵌 xterm.js + Inbox 审批"]
    end

    subgraph Daemon["Background Daemon (swarmoo daemon, Notify + 3s 维护)"]
        IPC["Local IPC<br/>Unix Socket (0600) / Win Named Pipe + SWARMOO_WORKER_TOKEN"]
        DEBUG["Local Web Debug API<br/>127.0.0.1:7788 (含 17 条编排路由，与 GUI / docs/api.md 三方同步)"]
        REMOTE["Remote Access Actor<br/>Loopback HTTP/WS + Pure-Rust CF Quick Tunnel"]
        ORCH["OrchestrationEngine (orchestrator/)<br/>Boost / Swarm + Bus + StallMonitor / Teamwork + Goal / 3-Layer Audit / Handoff"]
        SCHED["Deterministic Scheduler (scheduler.rs)<br/>DAG + Risk Lanes A/B/C + Race + EngineRouter + Adjudication"]
        LEASE["ScopeLeaseTable (lease.rs)<br/>逻辑 scope + write_allowlist 前缀/glob 互斥锁"]
        RATCHET["RatchetExecutor (ratchet.rs)<br/>冻结 bundle.ratchets + 未受信脚本阻断 + .swarmoo/** 写保护"]
        WORKERS["WorkerBackend (worker_runner.rs)<br/>Headless CLI + NDJSON 归一化 + 进程组抢占/回收 + WorkerLogProjector"]
        BOTHUB["BotHub (bot_hub.rs)<br/>Track-1 常驻 PTY Bot + Hot Handoff + 60% 上下文轮换"]
        COLLAB["Collab & Capabilities (collab.rs)<br/>Chat @mention / Inbox / Blackboard CAS / Skill Telemetry"]
        STORE["SQLite WAL v3 (swarmoo-store)<br/>tasks + worker_runs + 9 张编排/审计/Handoff/Swarm Bus 表 + Savepoint"]
        CAPS["CapabilityLibrary (swarmoo-capabilities)<br/>Project > Global > Builtin + 4 层合并 + @vN 回滚 + 不可变 bundle"]
    end

    subgraph CLIs["本机原生 Coding CLI"]
        T1["Track-1 PTY Bot: 6 款 CLI (Claude/Codex/AGY/OpenCode/Pi/dsh-tui)"]
        T2["Track-2 Headless Worker: Claude 2.1.352 / Codex 0.180.0 / AGY 1.6.4"]
    end

    GUI & TUI & CLI <--> IPC
    DEBUG <--> IPC
    WEB <--> REMOTE
    IPC & REMOTE <--> ORCH & SCHED & BOTHUB & COLLAB
    ORCH <--> LEASE & RATCHET & WORKERS & STORE & CAPS
    SCHED <--> LEASE & RATCHET & WORKERS & STORE & CAPS
    BOTHUB <--> STORE & CAPS & T1
    WORKERS <--> T2
    COLLAB <--> STORE & CAPS
```

### 1.1 单二进制子命令

| 命令 | 行为 |
| :--- | :--- |
| `swarmoo` | 启动桌面 GUI（`eframe`+`wgpu`），附着或静默拉起 Daemon；顶部导航固定为 `Projects \| Bots \| Chat \| Kanban \| Inbox \| Settings`，其中 `Kanban` 提供 3 路切换 `Tasks \| Runs \| Blackboard` |
| `swarmoo tui` | 启动终端界面（`ratatui`+`crossterm`），支持常驻 Bot PTY 交互、只读 Worker Run 终端流以及只读 `Orchestration` 编排监控面板（`[RO]`/`[只读]`） |
| `swarmoo daemon` | 后台服务管理（`run` / `stop` / `status` / `install-service` / `uninstall-service`），内置 `127.0.0.1:7788` Web Debug API（`--debug-api-port`/`--debug-api-cors`/`--debug-api-token`）与内嵌 `GET /api.md` |
| `swarmoo mcp` | 启动 stdio **25 工具** MCP Server（17 基础协作/能力工具 + 8 个 Worker 安全编排/Swarm Bus 工具：`orchestration_list`、`orchestration_status`、`orchestration_propose_plan`、`orchestration_audit_submit`、`orchestration_handoff_get`、`swarm_bus_post`、`swarm_bus_read`、`swarm_bus_ack`；人类专属控制工具不暴露；对 Worker 强制 fail-closed `bundle.policy.allowed_swarmoo_tools` 校验与 `SWARMOO_WORKER_TOKEN` 透传） |
| `swarmoo orchestrate / goal` | 启动与控制多智能体编排（`start`/`list`/`show`/`pause`/`resume`/`cancel`/`rotate`/`handoff`/`propose-plan`/`approve-plan`/`approve-ratchet`/`audit`/`adjudicate`/`bus {post,read,ack}`）；`swarmoo goal` 为 `Teamwork` 单目标别名（`entry_alias="goal"`，强制至少 1 条客观 `CompletionCriterion`） |
| `swarmoo skill / prompt / scenario / capability` | 管理统一能力库（列表、读取、保存、外部 `SKILL.md` 目录导入、脚本信任审批、`@vN` 历史回滚、4 层绑定与 Effective Context Preview） |
| `swarmoo task / worker` | 创建/管理 Risk Lane (`fast`/`standard`/`full`)、Race 双工作树、DAG 依赖、结构化 `BLOCKER`/`NIT` 审校、人工 `Accept`/`Drop` 裁决、冻结 Ratchets 及 Worker Run 日志/取消（支持 `worker list --orchestration-run-id`） |
| `swarmoo inbox / bb / chat / msg / bot / project / status` | 协作与发现命令（支持跨项目 `@<proj>:<bot>` 与 `project list`；IPC 信封自动附带 `SWARMOO_WORKER_TOKEN` 并在 `RequestContext` 统一解析运行上下文） |
| `swarmoo __shim <tool> [args...]` | 内部隐藏子命令：由 `PATH` shim 回调 Daemon 进行分级安全门禁裁决 |

---

## 2. Clean-Break Workspace Crate DAG

采用无历史包袱的纯 Rust 多 Crate 工作区（所有字体、像素图集、Prompts、Skills、Scenarios、清单、Web SPA 与 `docs/api.md` 均编译期静态内嵌）：

```text
swarmoo/
├── Cargo.toml
├── font/                         # 内嵌 JetBrainsMono-{Regular,Bold}.ttf
├── assets/
│   ├── prompts/                  # 11 个内置角色 Prompt (admin, worker, reviewer, final_reviewer, planner, memory_compactor, sleepytoken_picker, challenger, spec_auditor, adversarial_auditor, handoff_distiller)
│   ├── skills/                   # 4 个内置可组合 Skill (check-changed, deslop, tdd-seam, adversarial-review)
│   ├── scenarios/                # 3 个内置 Scenario (bugfix-fast, feature-standard, critical-full)
│   ├── sprites/                  # 构建期预烘焙 zlib BGRA8 JRPG 像素图集
│   └── manifests/                # Track-1 PTY CLI 状态检测 TOML 清单
├── docs/
│   ├── api.md                    # 编译期嵌入，由 GET /api.md 实时提供
│   └── adr/0001..0006            # 架构决策记录（含统一 Teamwork/Goal 引擎与双层 Handoff/三层清洁室审计）
├── web/                          # 内嵌远程 Web SPA (xterm.js + Inbox 审批)
└── crates/
    ├── ghostty-vt-sys/           # libghostty-vt FFI（缺失时零 panic 回退）
    ├── swarmoo-vt/               # 安全 VT 封装与 RenderFrame
    ├── swarmoo-pty/              # 跨平台 PTY + Unix -pgid / Windows Job Object 清理
    ├── swarmoo-core/             # DTO、10 态 TaskStatus、RiskLane、编排领域模型、统一 IpcRequest/IpcEvent、脱敏与 i18n
    ├── swarmoo-tunnel/           # 纯 Rust CF Quick Tunnel（零 SSH/russh）
    ├── swarmoo-store/            # SQLite WAL v3 + group_commit + FTS5 + Savepoint + 9 张编排表 + 原子 token 记账
    ├── swarmoo-worktree/         # Git Worktree（含编排集成/里程碑/候选/任务子 Worktree、Checkpoint Trailer、safe landing）+ PATH/git shim 策略门禁
    ├── swarmoo-cli-adapter/      # Track-1 Bare Profile PTY + Track-2 Headless LaunchPlan（含编排环境变量与沙箱/工具禁用策略）& NDJSON Normalizer
    ├── swarmoo-quota/            # 额度探针、4 槽模型分档、Hot Handoff、Sleepytoken
    ├── swarmoo-capabilities/     # 纯文件系统 3 层能力库 + 4 层合并 + 不可变 bundle + 角色工具白名单 + 外部导入 + 模板包
    ├── swarmoo-memory/           # 5 优先级 Hot Memory + 轮换策略 + 双层 Generation Handoff（Deterministic Truth SHA-256 + Distiller）与外部镜像渲染
    ├── swarmoo-daemon/           # core.rs / orchestrator/{mod,auth,anti_tamper,criteria,boost,swarm,bus,teamwork,handoff_ops,audit}.rs / scheduler.rs / lease.rs / ratchet.rs / worker_runner.rs / bot_hub.rs / collab.rs / server.rs / debug_api.rs
    ├── swarmoo-mcp/              # 25 工具 stdio MCP Server（含 fail-closed bundle allowlist 与 Worker Token 透传）
    ├── swarmoo-gui/              # eframe + wgpu (Kanban Tasks | Runs | Blackboard、5-tab Run Detail Drawer、Inbox 编排审批卡、Settings -> Capabilities)
    ├── swarmoo-tui/              # ratatui 终端端（常驻 Bot PTY + 只读 Worker Run 流 + 只读 Orchestration 面板）
    └── swarmoo/                  # 单二进制薄 CLI 入口（含 orchestrate / goal）
```

---

## 3. 核心深模块与双适配器接缝（Deep Modules & Seams）

| 深模块 | 生产适配器 | 确定性测试替身 | 核心职责 |
| :--- | :--- | :--- | :--- |
| `OrchestrationEngine` (`orchestrator/`) | `NativeWorkerBackend` + `NativeRatchetRunner` + `WorktreeManager` + `SwarmooStore` | `ScriptedWorkerBackend` + `ScriptedRatchetRunner` + `StaticCliProbe` | 统一驱动 **Boost**（多轮 Author↔Challenger、并行探索候选、L1 快失败、plateau/预算保护）、**Swarm**（任务 DAG、独占 ScopeLease、隔离 **Swarm Bus** 与 3 类 **Stall Monitor**）及 **Teamwork**/**Goal**（里程碑 DAG、受控重规划、**Context Generation** 轮换、双层 **Generation Handoff**、3 层清洁室 **Independent Audit**、额度 failover 自动唤醒、启动崩溃对账） |
| `CapabilityLibrary` (`swarmoo-capabilities`) | 本地文件系统 + 内置资产（零 SQLite 依赖） | Tempdir + 内置资产 | `Project > Global > Builtin` 优先级、YAML frontmatter 校验与剥离、4 层合并、冻结 `.swarmoo/ratchets.yaml`、SHA-256 不可变 `bundle_hash`、角色工具白名单（`allowed_swarmoo_tools`）、symlink 安全外部导入、append-only `@vN` 回滚 |
| `Scheduler` (`scheduler.rs`) | `NativeWorkerBackend` + `NativeRatchetRunner` + `OsCliProbe` | `ScriptedWorkerBackend` + `ScriptedRatchetRunner` + `StaticCliProbe` | DFS 3-color DAG 环检测、下游 `Blocked -> Pending` 级联解锁、Risk Lanes A/B/C、Race 双 Worktree 与胜者合并/败者清理、异构审校路由与单引擎回退/确认、审校漏调 `task_review` 1x 自动续跑防卡死、`RatchetSingleFlight` 防重入 |
| `ScopeLeaseTable` (`lease.rs`) | 内存中 + SQLite `scope_leases` 持久化 | 独立单元测试 | Git 与非 Git 项目通用的逻辑 `scope` 与规范化 `write_allowlist` 前缀/glob 互斥锁；启动自动对账回收崩溃租约 |
| `RatchetExecutor` & Anti-Tamper (`ratchet.rs`, `orchestrator/anti_tamper.rs`) | `NativeRatchetRunner`（Unix `killpg` 超时强杀） | `ScriptedRatchetRunner`（支持 `enqueue_result`） | 仅执行启动前冻结的 `bundle.ratchets` 与人工审批通过的 `ProposedRatchet`；无条件保护 `.swarmoo/**`、`protected_paths` 与测试文件防篡改检测；客观评估 `CompletionCriterion`（`RatchetPass` / `FileExists` / `FileContains` / `CleanGitStatus` / `BlackboardKeyPresent`，阻断 symlink 越界） |
| `WorkerBackend` (`worker_runner.rs`) | `NativeWorkerBackend`（`stdin=null` + `setpgid`/`killpg` + `.jsonl` 落盘） | `ScriptedWorkerBackend` | 统一驱动 `claude 2.1.352`、`codex 0.180.0`（全旗标前置 `resume`）、`agy 1.6.4`（Reviewer/Auditor `--mode plan` 无 `--sandbox`），在 `tokio::select!` 下立即抢占静默 Worker 并经 `ReapGuard` 确保 DB 更新与回调完成后再唤醒等待方 |
| `PtyBackend` (`pty_backend.rs`) | `NativePtyBackend` | `ScriptedPtyBackend` | Track-1 常驻交互式 PTY Bot（`ProjectUpsert` 默认 `spawn_admin: false`，仅显式请求时创建） |

---

## 4. 事件驱动循环、编排不变量与安全边界

1. **零轮询事件循环（`server.rs`）**：使用 `tokio::sync::Notify` 响应所有任务、编排、审校、裁决、Worker 完成、Swarm Bus、Inbox 与额度变更事件，辅以 `3s` 低频维护定时器（`config.scheduler.maintenance_interval_secs`）驱动 Stall Monitor 与 `Paused(QuotaExhausted)` 自动唤醒。
2. **认证与权限栅栏（`orchestrator/auth.rs` + ADR-0006）**：
   - 每个编排 Worker 启动时由 Daemon 签发 RAM-only 256-bit `SWARMOO_WORKER_TOKEN`（退出即吊销），通过 IPC 信封和 Debug API `X-Swarmoo-Worker-Token` 路由至 `DaemonCore::handle_request_with_token`。
   - **人类专属控制栅栏**：`OrchestrationStart` / `Pause` / `Resume` / `Cancel` / `Rotate` / `ApprovePlan` / `ApproveRatchet` / `AdjudicateFinding` / `InboxResolve` 拒绝任何 Worker Token（`403 forbidden_worker_action`）。
   - **清洁室三层独立审计**：Layer 1 (`DeterministicRatchet`) 仅由 Daemon 内部写入；Layer 2 (`SpecConformance`)、Layer 3 (`AdversarialAudit`) 与 `Challenge` 必须由无历史上下文（`resume_session_id = None`）、只读、非作者且持有对应分配 Token 的 Auditor Worker 提交，并绑定不可变 `AuditSnapshotRef(audited_diff_digest, audited_base_commit_sha, audit_config_version)`，任何伪造或自审均返回 `403 untrusted_audit_origin`。
   - **原子控制与防竞态回收**：`pause_run` / `cancel_run` 持有 `dispatch_lock` 抢占活跃 Worker，等待 `ReapGuard` 在 DB 更新、原子 Token 记账（`add_orchestration_run_tokens`）与 `on_done` 全部完成后才释放等待信号，杜绝退出记账覆盖 `Paused`/`Cancelled` 状态。
3. **双层 Generation Handoff 与崩溃恢复（ADR-0005 / ADR-0006）**：
   - **Layer A（Deterministic Truth）**由 Daemon 直接从 SQLite WAL v3 与 Git 状态合成并做 SHA-256 校验；**Layer B（Distiller）**由有界只读 Worker 提炼，超时或异常时干净降级为纯 Layer A；落盘前经 `redact_secrets` 脱敏。
   - 启动时 `reconcile_on_boot` 自动处理 `Rotating`（已提交下一代 Handoff 则前滚，否则回滚且不重复递增代数）与 `Auditing`（检查 `Swarmoo-Checkpoint` trailer 或对比 `AuditSnapshotRef` 防 TOCTOU）。
4. **本地安全与三方同步边界（`AGENTS.md` Rule 1 & Rule 3）**：
   - Local Web Debug API 严格绑定 `127.0.0.1`（默认禁用通配 CORS），提供全部 **17** 条编排与 Swarm Bus REST 路由、`GET /api/v1/workers?orchestration_run_id=...` 及 5 类编排 SSE 事件（`OrchestrationUpdated`、`OrchestrationMilestoneUpdated`、`OrchestrationGenerationRotated`、`OrchestrationAuditRecorded`、`SwarmBusMessageAdded`）。
   - `swarmoo-gui`、`debug_api.rs`、`docs/api.md`（`GET /api.md`）与 `debug_api_contract.rs` 保持 1:1 同步；绝不读取、持久化或打印任何用户 OAuth Token / API Key。
5. **自动化验证矩阵**：
   - 领域/存储/记忆/工作树契约：`orchestration_contract`、`v3_orchestration_store`、`handoff_rotation_contract`、`orchestration_worktree`
   - Daemon 编排与调度套件：`orchestration_prefactor`、`orchestration_boost_swarm`、`orchestration_teamwork`、`daemon_seam`、`ten_project_collab_suite`、`orchestration_eight_projects_suite`
   - 接口与端到端契约：`debug_api_contract`（HTTP + `api.md` 对齐）、`mcp_server`（25 工具 + fail-closed policy）、`orchestrate_cli`、`e2e_blackbox`、`gui_contract`、`tui_seam`

---

## 5. 本地目录规范（`~/.swarmoo/`）

所有编排人类可读镜像严格存储在 Git **Worktree** 之外（ADR-0005），永不污染项目 `git status` 且可由 SQLite WAL v3 确定性重建：

```text
~/.swarmoo/                       # 可通过 SWARMOO_HOME 覆盖
├── config.toml                   # 全局配置（hot_token_budget=2500, scheduler, 4 槽分档）
├── swarmoo.db                    # SQLite WAL v3 数据库（单一权威状态源）
├── daemon.sock                   # Unix IPC Socket (0600)（Windows Named Pipe）
├── prompts/                      # 全局 Prompt 覆盖
├── skills/                       # 全局 Skill 覆盖与导入包
├── scenarios/                    # 全局 Scenario 覆盖
├── bundles/<bundle_hash>.json    # SHA-256 不可变能力快照（含冻结 ratchets 与工具白名单）
├── .versions/<kind>/<id>/v<N>/   # append-only 版本历史快照
├── profiles/<bot_or_run_id>/     # 隔离 Bare Profile 运行目录与 hot_context.md
├── shims/<bot_or_run_id>/        # PATH / git shim 安全门禁
├── worktrees/<project>/<slug>/   # 隔离 Git Worktree（含 Race 与 orch-<run_id>[-ms-<id>|-cand-<N>|-task-<slug>]）
├── projects/<project_id>/
│   └── orchestrations/<run_id>/  # Worktree 外部编排镜像（非 Git 追踪，可从 SQLite v3 重建）
│       ├── plan.md               # 里程碑计划与状态镜像
│       ├── generations/
│       │   └── gen-<NNNN>/
│       │       └── handoff.{json,md}
│       ├── failovers/
│       │   └── failover-<handoff_id>.md
│       └── audits/
│           └── ms-<milestone_id>-attempt-<attempt>.md
└── logs/
    └── workers/<run_id>.jsonl    # Headless Worker 原始 NDJSON 审计日志
```
