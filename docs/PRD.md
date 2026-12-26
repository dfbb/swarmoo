# Swarmoo 产品需求规格说明书（PRD）

> **文档状态**：已对齐（经 `/grill-me` 4 轮共 22 项架构与产品决策收口）
> **仓库地址**：https://github.com/dfbb/swarmoo（使用 `gh` 登录管理）
> **交付策略**：全量功能一次性设计与实现，不拆分 MVP 阶段

---

## 1. 项目定位与核心原则

**Swarmoo** 是本机多引擎 Coding CLI 的编排中心。

核心设计原则：
- **使用简单**：降低多 Bot、多模型协作门槛，屏蔽底层终端与编排噪音。
- **速度快**：采用 Rust 原生实现，单二进制交付，无 Electron 内存开销。
- **总成本低**：原生复用用户已有 Coding CLI 订阅额度，强制模型分档、熔断空转并自动利用重置前余量。
- **省心**：自动化完成 Bot 生命周期调度、状态监控、定向通信、故障切换与实证验收。
- **易于分享配置**：支持提示词包（ZIP）与脱敏 Project Template 一键导出、分享与复用。
- **零遥测与本地优先**：默认零遥测、零云端账号绑定、零 Token 读取与存储。

### 1.1 关键规格变更说明（相较原始草案）

| 变更点 | 原草案描述 | 本规格正式决策 | 变更原因 |
| :--- | :--- | :--- | :--- |
| 同引擎多 Bot 协作（原 4.4） | AGY/Claude 优先走原生 Swarm | **全部多 Bot 协作（含同引擎）统一走 Swarmoo Blackboard 与 Inbox**，且裸 Profile 显式禁用 CLI 原生 multi-agent | 换取全链路一致的状态观测、成本归因账本、熔断控制与 JRPG 地图联动 |
| 核心实体数量（原 3 & 6.5） | 第 3 节 6 实体，6.5 节另提任务看板与 Swarm 群聊 | **严格维持 6 核心实体**：任务看板作为 Blackboard 视图，Swarm 群聊作为 Chat 频道/子话题 | 保持架构精简，杜绝 Orca 式 6+ 重叠概念造成的心智负担 |
| 人类角色定位（原 1.3） | 补充“人类输入作为超级 Bot” | **人类为最高优先级超级 Bot（人类 > Admin Bot > 其他 Bot）**，自带独立 JRPG 像素头像，默认软抢占 + 支持 `Ctrl+C` 硬打断 | 统一交互模型，保障人类始终具备最高控制权 |
| 像素资产生成（原 7.5） | Nano Banana 生成像素动画 | **仅在构建期预生成并内嵌固定素材包**，不做运行时动态生图 | 保证单二进制离线零成本开箱即用 |
| 重置卡（原 8.1） | 自动使用重置卡 | 抽象为**可插拔的额度重置/续期动作钩子**（`3rd/sleepytoken` 无内置重置卡） | 避免硬编码未公开私有接口，保持跨引擎扩展性 |
| 反脆弱护栏（原 11.3） | 待研 `bot.md` / `orca.md` | **正式纳入全部 5 项反脆弱机制**（防 Token 焚化炉、PoW 实证与异构审校、1 Admin + 短生命周期 Worker、声明式 Worktree + 进程树清理、Hot Handoff 额度故障切换） | 从根源规避多 Agent 编排器已知痛点 |

---

## 2. 技术基础与运行约束

### 2.1 语言、平台与单二进制交付
- **语言**：Rust（Edition 2024）。
- **平台**：Windows、Linux、macOS 全平台原生支持。
- **单二进制多子命令**：单一可执行文件 `swarmoo`（默认启动桌面 GUI 并自动拉起/附着后台 Daemon；内置 `tui` / `daemon` / `mcp` / `inbox` / `bb` / `chat` / `msg` 子命令）。
- **全资源内嵌**：内置字体（`font/JetBrainsMono-Regular.ttf`、`font/JetBrainsMono-Bold.ttf`）、预烘焙 JRPG 像素图集、Web 远程前端静态资源、提示词模板及 CLI 检测清单均在编译期内嵌进可执行文件。

### 2.2 支持的 Coding CLI（分层适配）

| 分层 | 支持引擎 | 适配深度 |
| :--- | :--- | :--- |
| **Tier-1（全特性深度集成）** | **Claude Code**、**Codex**、**AGY（Antigravity）** | 完整支持裸 Profile 隔离、OSC/屏幕清单 + 轻量 Hook 状态检测、精准额度探测、原生沙箱参数与 Sleepytoken 默认无人值守调度 |
| **Tier-2（通用 PTY 适配）** | **OpenCode**、**Pi**、**dsh-tui** | 通过通用 PTY 适配层 + `swarmoo` CLI 子命令 + `PATH`/git shim 门禁接入；额度探测走日志匹配与外部停止钩子，进阶能力按需补齐 |

### 2.3 原生 CLI 与零信任账号安全
- 每个 Bot 即后台 PTY 中直接运行的原生 Coding CLI 二进制进程，**Bot 与 PTY 严格 1:1 绑定**。
- OAuth、限流与套餐额度完全复用用户本机已登录状态；**Swarmoo 不读取、不解析、不存储任何认证 Token 或 API 凭据**。
- 桌面 GUI 关闭后，Background Daemon 默认**保持后台常驻**（系统托盘/状态栏可控；可选安装 `launchd` / `systemd` / Windows Task Scheduler 开机自启）；运行长任务时自动防系统休眠（`caffeinate` / `systemd-inhibit` / `SetThreadExecutionState`）。
- 全部本地状态、数据库、Worktree 与配置统一收敛于 **`~/.swarmoo/`**（支持 `SWARMOO_HOME` 环境变量覆盖）。

### 2.4 内置 Terminal 与远程访问（复用 `3rd/dorat`，不含 SSH）
- 终端引擎与 PTY 后端直接从 `3rd/dorat` 抽取复用（`dorat-pty` + `dorat-vt`/`libghostty-vt`）。
- 远程访问完整复用 `dorat` 链路：纯 Rust Cloudflare Quick Tunnel（无需 `cloudflared` 二进制）+ 固定书签引导（Ed25519 签名公告）+ 局域网 HTTP/WS 直连，**不含 SSH**。
- 远程功能**默认关闭、一键启停、零云端账号与零遥测**；Web 端提供密码/Cookie 鉴权，支持 **Bot PTY 实时查看/操作** 及 **全局 Inbox 审批闭环**。

### 2.5 裸 Profile 模式
- 支持将各 Coding CLI 启动为独立裸 Profile，剥离用户原有的 **MCP、Skills、Plugins、`AGENTS.md` 及其他非必要扩展**，同时通过白名单凭据目录/环境变量保留用户原生 OAuth 登录态。
- **默认策略**：Worker Bot 默认开启裸 Profile；Admin Bot 可按需选择是否继承用户配置。
- **防旁路约束**：裸 Profile 下显式禁用 CLI 原生 multi-agent/Swarm 功能，防止 Worker 绕过 Swarmoo 成本账本与熔断器私自派生子 Agent；仅按需注入 Swarmoo 极简 MCP 或内置 `swarmoo` CLI 子命令。

---

## 3. 核心实体与优先级模型

系统严格维持 **6 个核心实体**，禁止引入冗余抽象：

| 实体 | 定义与职责边界 |
| :--- | :--- |
| **Bot** | 绑定 1 个独立 PTY 的 CLI 实例，拥有持久身份、本地化昵称、JRPG 像素形象与 10 态状态机 |
| **Project** | 协作空间，默认绑定 **1 个主 Git 仓**（可挂载若干只读参考仓），包含 1 个常驻 Admin Bot、共享 Chat 与 Blackboard |
| **Chat** | 项目共享消息流，承载人机讨论与多模型辩论；具体开发任务的局部讨论折叠为 Chat 内的 **Swarm 频道/子话题** |
| **Inbox** | 面向动作的定向待处理队列，分**全局用户 Inbox**（仅聚焦需人类拍板/审批/解除阻塞/验收的事项）与 **Bot Inbox**（定向派活、回报、报错、唤醒） |
| **Blackboard** | 项目级持久化共享知识与结构化状态库，支持 Key 级版本号 + CAS 更新，按 `Project / Swarm / Bot` 分层隔离；**任务看板（Kanban）作为 Blackboard 任务表的专用视图** |
| **Scheduler** | 唯一的生命周期、持久化事件队列（去重/重试）、熔断监控与 Bot 唤醒调度器 |

### 3.1 人类超级 Bot 与抢占语义
- 人类用户在系统中作为最高优先级的**超级 Bot**建模，拥有独立 JRPG 像素形象（随主题对应团长/老板/老师）。
- **绝对优先级**：`人类超级 Bot > Project Admin Bot > 普通 Worker Bot`。
- **抢占语义**：人类输入默认执行**软抢占**（消息与指令直接插队至目标事件队列最前，待当前原子步骤结束后立即响应并优先于一切后台调度）；用户随时可切入任意 Bot 的 PTY 发送 `Ctrl+C` 执行**硬打断**。

---

## 4. Bot 编排与主从协作

### 4.1 身份、形象与 10 态标准状态机
- 每个 Bot 拥有本地化昵称（内置中/英双语昵称池，如中文：大超、小美、阿狗；英文：Bob、Alice、Allen）。
- 所有 Bot 统一遵循 **10 态标准状态机**，每种状态对应 1 种独立 JRPG 像素表情与动画：

| # | 状态枚举 | 语义说明 |
| :--- | :--- | :--- |
| 1 | `Idle` | 待命空闲 |
| 2 | `Thinking` | 规划方案 / 深度推理 |
| 3 | `Coding` | 编辑代码 / 生成补丁 |
| 4 | `Running` | 执行构建、测试或终端命令 |
| 5 | `Communicating` | 群聊发言、收发 Inbox 或写 Blackboard |
| 6 | `Reviewing` | 只读代码审查 / 检查 Diff |
| 7 | `WaitingHuman` | 触发门禁审批、遇到阻塞，等待人类介入 |
| 8 | `Done` | 通过 PoW 门禁，交付完成 |
| 9 | `Error` | 运行报错或触发硬熔断 |
| 10 | `Sleeping` | 额度耗尽、冷却等待或已休眠 |

### 4.2 防「剧场效应」的主从收敛与统一四角色创建
- **拓扑收敛**：每个 Project 默认维护 **1 个常驻 Admin Bot + 按任务按需拉起的角色 Bot（`Planner`、`Worker`、`Reviewer`）**，验收后自动销毁短生命周期 `Worker`，杜绝多个常驻角色 Bot 反复闲聊、污染分支与放大上下文开销。
- **统一四角色默认（无需独立模式开关）**：多角色协作差异直接收敛到标准 Bot 创建流程，全部经由 Swarmoo Blackboard + Inbox 驱动（不论单引擎还是跨引擎）：
  1. **`Admin`**：`Planner` 槽位、完整 Profile、主仓库读写，负责拆解计划与全局调度。
  2. **`Planner`**：`Planner` 槽位、完整 Profile、主仓库只读（使用 `planner.md`），负责方案规划与顾问诊断。
  3. **`Worker`**：`Coder` 槽位、默认 Bare Profile、独立 Git Worktree 读写，验收后自动销毁。
  4. **`Reviewer`**：`Reviewer` 槽位、默认 Bare Profile、主仓库只读，负责异构实证审校。
- **群聊路由**：人类在 Project Chat 未 `@` 指定对象时，默认路由给 Admin Bot 拆解执行；显式 `@某Bot` 时，以人类最高优先级直达目标 Bot。

---

## 5. Project、Worktree 隔离与模板分享

### 5.1 Worktree 隔离与声明式环境引导
- 采用参考 `3rd/herdr` 的 Git Worktree 管理机制，按**任务/Worker Bot 粒度**创建独立分支与工作目录（主仓默认只读或归 Admin Bot 视图，避免并发写冲突）。
- 支持项目根或配置内的 **`workspace.yaml`** 声明式环境引导：
  - `.env` 与本地只读配置注入；
  - 依赖目录（如 `node_modules`、`target`）CoW/软链缓存复用，消除 Worktree 环境漂移；
  - 文件写入路径白名单；
  - 退出时按 OS 进程组（Unix `-pgid`）或 Windows Job Object 强制清理孤儿进程（如残留 dev server/watcher）。

### 5.2 分级安全门禁与双层软硬防护
- **默认分级门禁**：
  - **自动放行**：隔离 Worktree 内的代码读写、构建测试执行与本地 `git commit`（禁用仓内不可信 hooks 与 `core.fsmonitor`）。
  - **必须进全局 Inbox 审批**：`git push`、合并主分支、`git reset --hard`、跨出 Worktree 的破坏性删除及外部副作用操作。
- **可选 YOLO 模式**：支持按 Project 或 Bot 显式开启全自动 YOLO 开关，跳过人工审批门禁（CLI 自身交互卡住或熔断报错时仍入 Inbox）。
- **弱沙箱 CLI 双层防护**：对缺乏原生工具禁用列表的 Tier-2 CLI（OpenCode/Pi/dsh-tui），在 Worktree 隔离基础上叠加临时 `PATH`/git shim，在运行期拦截高危命令并挂起转 Inbox 审批。

### 5.3 Project Template 提炼与分享
- 支持将任意现有 Project 一键提炼为便携 Template（ZIP/YAML 包），内含：Bot 角色配置、模型分档偏好、自定义提示词覆盖、Blackboard 初始键规范、`workspace.yaml` 模板与 JRPG 主题设置。
- **强制脱敏**：导出时自动剥离一切本机绝对路径、`.env` 内容、密钥、聊天记录与账号标识，保证可安全公开分享，新建 Project 时可直接套用。

---

## 6. 通信、状态检测与反脆弱协作闭环

### 6.1 混合通信机制（零入侵优先）
- **状态检测**：复用 `dorat`/`herdr` 的 OSC 序列 + TOML 屏幕模式清单 + 轻量 Hook（支持的 CLI 上报会话与生命周期事件），实时映射到 10 态状态机。
- **唤醒与投递**：统一走持久化 Event Queue（支持去重与退避重试）→ Scheduler → PTY 延迟粘贴注入（含 300ms 提交延迟与阻塞态保护，不向 `WaitingHuman` 弹窗盲目灌字）。
- **Bot 结构化通信**：内置 `swarmoo` CLI 子命令（`swarmoo inbox` / `swarmoo bb` / `swarmoo chat`）供全部 6 款 CLI 零入侵调用；同时提供极简 **Swarmoo MCP**（仅暴露 5–8 个核心工具，支持在裸 Profile 下自动按需注入），兼顾低 Token 消耗与结构化可靠性。

### 6.2 信息分工规范

| 信息内容 | 承载位置 | 底层机制 |
| :--- | :--- | :--- |
| 新想法、需求讨论、多模型辩论 | Project Chat（主频道） | SQLite 持久化消息流 |
| 具体开发任务的局部协作 | Project Chat（Swarm 子话题） | 按 Task/Swarm 隔离线程 |
| 已确认需求、架构决策、技术规范 | Project Blackboard | Key 级版本号 + CAS |
| 任务状态、依赖关系、验收条件 | 任务看板（Blackboard 视图） | 结构化任务表 + 服务端签发键 |
| 需人类审批、阻塞求助、成品验收 | 全局用户 Inbox（高优） | 4 类强关注事件过滤 |
| Bot 间定向请求、报错、唤醒 | Bot Inbox + Event Queue | 持久化去重队列 |

### 6.3 实证交付门禁（PoW）与异构交叉审校
- **PoW 门禁**：Worker 将任务标记为 `Done` / `Ready for Review` 前，必须提交可核查的实证载荷（实际运行的构建/测试命令、退出码、关键输出摘要与 `git diff --stat`）；无实证不允许进入验收态。
- **异构模型只读交叉审校**：支持由不同于编码引擎的模型（如 Codex 编码 → Claude/AGY 审校）以**只读无写工具模式**审查 Diff；每条阻断意见必须附 `file:line` 与复现依据，最多触发 **1 轮自动返工**，仍未通过则升级进人类 Inbox 裁决。

---

## 7. 用户界面与可视化协作

### 7.1 桌面 GUI 与 TUI 分工

| 能力 | 桌面 GUI（`egui` + `wgpu`） | TUI（`ratatui` + `crossterm`） |
| :--- | :--- | :--- |
| 鼠标与快捷键 | 全支持 | 全支持 |
| 查看/切换/直操 Bot PTY | 全支持（直渲 `dorat-vt` 帧） | 全支持（直渲 `dorat-vt` 单元格） |
| Project / Bot / 模板管理 | 全支持 | 不要求 |
| Chat / 全局 Inbox / Blackboard 看板 | 全支持 | 不要求 |
| 提示词管理 / 额度监控 / 远程开关 | 全支持 | 不要求 |
| JRPG 交互式协作像素地图 | 全支持 | 不要求 |
| 界面语言 | 内置中文 / 英文双语切换 | 内置中文 / 英文双语切换 |

### 7.2 全局 Inbox（Attention-First）
- 全局 Inbox 置顶聚合跨 Project 需人类处理的 4 类事件：**决策确认、高危审批、阻塞/熔断告警、带 PoW 的交付验收**，默认折叠 Bot 内部通信噪音。

### 7.3 可交互 JRPG 像素协作地图
- 按 Project 独立呈现，全部使用构建期预生成的 JRPG 像素动画素材包，内置 3 套主题：
  1. **勇者打魔王**（人类=团长、Admin=军师、Worker=冒险者、任务/Bug=Boss）
  2. **办公室模拟**（人类=老板、Admin=项目经理、Worker=工位开发、Blackboard=白板）
  3. **上课教室**（人类=老师、Admin=班长、Worker=学生、Blackboard=黑板）
- **交互总控**：场景不仅是状态展示——点击任意 Bot 角色立即切换并聚焦其 PTY 终端/详情面板；点击 Bot 间飞行的消息气泡直接展开对应的 Chat 或 Inbox 详情。

---

## 8. 模型额度监控、防焚化炉与 Sleepytoken

### 8.1 额度监控与防 Token 焚化炉
- **多引擎额度探测（复用 `3rd/sleepytoken`）**：
  - Codex：解析近期 `.jsonl`/`.zst` 会话 `rate_limits`（5h + 周额度）；
  - Claude Code：解析近期会话错误尾与恢复状态；
  - AGY：调用 `agy usage --json`（5h + 周额度）；
  - Tier-2 引擎：运行日志限流模式匹配 + 可配置的外部 fail-closed 停止钩子。
- **实时归因账本**：按 Project / Bot / 角色 / 模型实时统计耗时、轮次、估算消耗与滑动窗口余量。
- **强制模型分档（最小花费策略）**：系统强制区分 `Planner`、`Coder`、`Reviewer`、`Automation/Summarizer` 四个槽位；后台自动化与摘要默认锁定低价模型，调用旗舰模型需显式策略放行。
- **确定性优先与硬熔断**：定时探针与事件路由 100% 确定性执行（0 空转 Token）；单任务触发**连续 3 次同类错误、超最大轮次或超时**时立即冻结 Bot、保存现场快照并推送全局 Inbox。
- **跨引擎/多账号 Hot Handoff**：支持同引擎多配置目录账号（如 `CLAUDE_CONFIG_DIR`/`CODEX_HOME`）及跨引擎备用池；主引擎触及留存阈值或限流时，自动打包结构化交接快照并热切换至备用账号/引擎继续执行。
- **可插拔重置卡动作**：提供统一配置入口声明各 CLI/用户的额度重置或续期命令钩子及自动触发条件。

### 8.2 Swarmoo 自身 LLM API（可选非必须）
- 默认**零自带 API**：全部编排、熔断与状态判断由 Rust 确定性逻辑完成，归纳/压缩/挑想法默认委托给指定低价 CLI Bot。
- 仅在设置中提供**可选的自定义 OpenAI-compatible LLM API** 入口，供用户按需接入高速廉价 API 加速后台摘要。

### 8.3 剩余额度自动利用（参考 `3rd/sleepytoken`）
- **开关与数据源**：**默认关闭**，由用户按 Project / 引擎显式开启并勾选数据源（内置：Swarmoo 托管会话、用户指定 Markdown/Obsidian 目录、仓内 `TODO/ROADMAP/IDEAS.md`、`gh` Issues）。
- **脱敏保护**：送入想法筛选前强制执行 `ideas::redact`（剥离 API Key、Token、密码、敏感邮箱）。
- **触发条件与边界**：当引擎距额度重置 **≤2h**（可配置）且剩余额度 **≥20%**（可配置）时自动触发；默认**仅调度具备原生沙箱的 Tier-1 引擎**（可在设置中放开）；全流程在独立 `sleepytoken/<date>-<idea>` Worktree 分支自动完成并附 PoW 测试报告，成果落入全局 Inbox 待用户验收合并（非 YOLO 下不自动 push）。

---

## 9. 长期记忆与抗上下文腐烂

彻底杜绝以扁平 `MEMORY.md` 作为唯一长期记忆，构建**三层记忆 + Repo-as-Truth** 体系：
1. **Hot 层（≤1.5K tokens 常驻）**：仅包含当前项目核心硬约束与活跃 Blackboard 关键指针，严格控长，绝不混入流水日志。
2. **Warm 层（按需检索）**：基于 SQLite FTS5 索引的结构化知识条目 + 分层 Blackboard（`Project / Swarm / Bot`）+ 仓内真值文档（`SPEC`、`ADR`、`NOTES`），支持版本与乐观并发控制。
3. **Cold 层（冷归档）**：完整 Chat 历史、任务审计记录与已完结 Worker 会话轨迹，仅在显式检索时按片段召回。
4. **抗腐烂机制**：
   - 自动化/定时任务运行于**短生命周期独立子会话**，结果仅以精简摘要回写，不污染主对话；
   - Bot 上下文占用达到阈值（如 **~60%** 或完成里程碑）自动触发**会话轮换**，生成结构化 `handoff.md` 后重启清爽上下文续跑；
   - 记忆压缩任务在**只读无写工具沙箱**中执行，杜绝压缩阶段误改代码。

---

## 10. 提示词管理与土豆姐方法论

### 10.1 提示词管理界面与 ZIP 备份安全
- GUI 提供独立全局提示词管理界面，按角色/流程分类（`Admin`、`Planner`、`Worker`、`Reviewer`、`Sleepytoken Picker`、`Memory Compactor`），采用 **Markdown + YAML frontmatter** 存储。
- 每条提示词支持单独查看、编辑与一键恢复内置默认。
- 支持**全量导出为单个 ZIP** 及 **导入 ZIP 覆盖当前配置**；执行覆盖导入前系统**强制自动生成带时间戳的本地快照备份**，支持一键回滚。

### 10.2 提示词编写规范（土豆姐 `poteto-method`）
所有内置提示词综合参考 `3rd/sandcastle`、`3rd/cli-agent-orchestrator`、`3rd/herdr`，并统一采用**土豆姐（Lauren Tan）4 步方法论**重写：
1. **开口对齐**：动手前强制复述目标、交付物与验收边界；
2. **极限目标 / 拒绝保姆微操**：给出清晰高标准目标与硬约束，避免冗长步骤微操；
3. **实证与对抗验收**：要求提供真实运行的测试/命令实锤，主动尝试“搞崩改动”，删除未验证猜测；
4. **沉淀转门禁**：将反复出现的软约束收敛为确定性 Lint/CI 门禁与 `workspace.yaml` 规则，定期清理过时冗余文档。
